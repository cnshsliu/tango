//! `task` ported from src/core/tools/task.ts: built-in sub-agents, config merge, description
//! assembly and the execute validation/formatting. The host supplies run/start (models,
//! sessions, permissions) through the TaskDeps trait, exactly like the TS deps object.
use crate::tools::{error, text, truncate};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct SubAgentDef {
    pub name: String,
    pub description: Option<String>,
    pub instruction: Option<String>,
    pub model: Option<String>,
    pub readonly: bool,
}

pub fn builtin_subagents() -> Vec<SubAgentDef> {
    vec![
        SubAgentDef { name: "explore".into(), description: Some("fast read-only investigation: find code, explain how something works, review a change, research the web".into()), instruction: None, model: None, readonly: true },
        SubAgentDef { name: "general".into(), description: Some("multi-step work that may edit files and run commands in the current directory".into()), instruction: None, model: None, readonly: false },
    ]
}

pub fn def_from_value(v: &Value) -> Option<SubAgentDef> {
    let name = v.get("name").and_then(Value::as_str)?;
    Some(SubAgentDef {
        name: name.to_string(),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
        instruction: v
            .get("instruction")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
        model: v
            .get("model")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
        readonly: v.get("readonly").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Built-ins first; a config entry with a built-in's name replaces it.
pub fn all_sub_agents(custom: &[Value]) -> Vec<SubAgentDef> {
    let mut by_name: Vec<SubAgentDef> = builtin_subagents();
    for v in custom {
        let name = match v.get("name").and_then(Value::as_str) {
            Some(n) => n,
            None => continue,
        };
        if !regex::Regex::new(r"^[\w.-]{1,40}$").unwrap().is_match(name) {
            continue;
        }
        if let Some(d) = def_from_value(v) {
            match by_name.iter_mut().find(|x| x.name == name) {
                Some(slot) => *slot = d,
                None => by_name.push(d),
            }
        }
    }
    by_name
}

pub fn description(list: &[SubAgentDef]) -> String {
    let lines: String = list
        .iter()
        .map(|d| {
            let blurb = d
                .description
                .clone()
                .or_else(|| {
                    d.instruction
                        .as_ref()
                        .map(|s| s.chars().take(120).collect())
                })
                .unwrap_or_default();
            format!(
                "- {}{}: {}",
                d.name,
                if d.readonly { " (read-only)" } else { "" },
                blurb
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Delegate a focused task to a sub-agent with a fresh context. It sees none of this conversation, so the prompt must carry every detail it needs (paths, goal, what to report). Only its final report comes back, which keeps this context small. Use it proactively for investigation, review and research; do small, tightly scoped lookups yourself. Use foreground for reasoner: its report always returns in the tool result, even if background was requested. For any other agent, background: true returns at once; its progress and report arrive later while you keep working. Background agents share this workspace: a writable background agent (general) can edit files and run commands concurrently, so avoid overlapping edits unless the work is disjoint. Read-only agents have no bash: ask them for read/grep/find/ls/web work only, and name the directories to search (a scan of the whole home directory is slow).\nAgents:\n{lines}"
    )
}

pub struct TaskRunResult {
    pub text: String,
    pub session_id: String,
    pub ok: bool,
    /// the resolved provider/model id the sub-agent actually ran on (empty when unknown).
    /// A model id, never a group name: `def.model` → `roles.subagent` → the parent's model.
    pub model: String,
}

pub trait TaskDeps {
    fn sub_agents(&self) -> Vec<Value>;
    fn run(&self, def: &SubAgentDef, input: &Value) -> TaskRunResult;
    fn start(&self, def: &SubAgentDef, input: &Value) -> Result<String, String>;
}

const MAX_RESULT: usize = 20_000;

pub fn write_effect(deps: &dyn TaskDeps, input: &Value) -> bool {
    let name = input
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("explore");
    !all_sub_agents(&deps.sub_agents())
        .iter()
        .find(|d| d.name == name)
        .map(|d| d.readonly)
        .unwrap_or(false)
}

pub fn execute(deps: &dyn TaskDeps, input: &Value) -> Value {
    let name = input
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("explore")
        .to_string();
    let list = all_sub_agents(&deps.sub_agents());
    let def = match list.iter().find(|d| d.name == name) {
        Some(d) => d.clone(),
        None => {
            return error(format!(
                "unknown sub-agent \"{name}\"; available: {}",
                list.iter()
                    .map(|d| d.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    };
    let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
    if prompt.trim().is_empty() {
        return error("task: empty prompt".into());
    }
    let desc = input
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let background = input["background"].as_bool().unwrap_or(false);
    // A reasoner handoff is a dependency of the very next model request. A detached
    // worker can outlive that request (or be killed when a one-shot CLI exits). Every
    // other agent — read-only or writable — may run in the background.
    if background && name != "reasoner" {
        return match deps.start(&def, input) {
            Err(e) => error(e),
            Ok(id) => text(format!("started background task {id} ({name}: {desc}). Its report arrives as a message when done; keep working meanwhile.")),
        };
    }
    let r = deps.run(&def, input);
    let body = if r.text.trim().is_empty() {
        "(the sub-agent ended without a report)".to_string()
    } else {
        r.text.trim().to_string()
    };
    // The header keeps its "[name · session id]" shape and appends the model the run ended on,
    // so both the parent model and the user see which lane actually did the work. No model
    // known (a run that died before it resolved one) keeps the old two-field header.
    let mut header = format!("[{name} · session {}", crate::session::short_id(&r.session_id));
    if !r.model.trim().is_empty() {
        header.push_str(&format!(" · {}", r.model.trim()));
    }
    let out = format!("{}]\n{}", header, truncate(&body, MAX_RESULT));
    if r.ok && (name != "reasoner" || !r.text.trim().is_empty()) {
        text(out)
    } else {
        error(out)
    }
}

#[test]
fn reasoner_is_joined_but_other_tasks_can_detach() {
    use serde_json::json;
    let deps = MockDeps { custom: vec![json!({"name":"reasoner", "readonly":true})] };
    let call = |name: &str| execute(&deps, &json!({"agent":name,"background":true,"prompt":"diagnose"}));
    assert!(call("reasoner")["content"][0]["text"].as_str().unwrap().contains("report:reasoner:diagnose"));
    assert!(call("explore")["content"][0]["text"].as_str().unwrap().contains("started background task"));
    // A writable agent can detach too: it shares the workspace, its progress and report arrive later.
    assert!(call("general")["content"][0]["text"].as_str().unwrap().contains("started background task"));
    assert_eq!(call("general")["isError"], json!(null));
    let failed_start = execute(&deps, &json!({"agent":"general","background":true,"prompt":"failstart"}));
    assert_eq!(failed_start["isError"], true);
    let failed = execute(&deps, &json!({"agent":"reasoner","background":true,"prompt":"failrun"}));
    assert_eq!(failed["isError"], true);
}

/// The header keeps its `[name · session id]` shape (that prefix is what readers key on) and
/// appends the resolved model id the run ended on, so the parent — and the user reading the
/// transcript — sees which model did the work instead of guessing from the group name.
#[test]
fn task_header_names_the_model_it_ran_on() {
    use serde_json::json;
    let deps = MockDeps { custom: vec![] };
    let out = execute(&deps, &json!({"agent":"explore","prompt":"p","description":"d"}))["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let head = out.lines().next().unwrap();
    assert!(head.starts_with("[explore · session "), "prefix kept: {head}");
    assert!(head.contains("· anthropic/claude-test]"), "model named: {head}");
}

/// Deterministic deps for parity: run echoes the prompt, start fails on "failstart".
pub struct MockDeps {
    pub custom: Vec<Value>,
}

impl TaskDeps for MockDeps {
    fn sub_agents(&self) -> Vec<Value> {
        self.custom.clone()
    }
    fn run(&self, def: &SubAgentDef, input: &Value) -> TaskRunResult {
        let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
        TaskRunResult {
            text: format!("report:{}:{}", def.name, prompt),
            session_id: "sess-abcdef123456".into(),
            ok: !prompt.contains("failrun"),
            model: "anthropic/claude-test".into(),
        }
    }
    fn start(&self, def: &SubAgentDef, input: &Value) -> Result<String, String> {
        let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
        if prompt.contains("failstart") {
            Err(format!("cannot start {}", def.name))
        } else {
            Ok("bg-1".to_string())
        }
    }
}
