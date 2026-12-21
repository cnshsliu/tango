//! The built-in tool set (host.ts buildTools): schemas from tool_schemas.json (generated from
//! the TS registry by scripts/gen-tool-schemas.mjs), dispatch by name, and writeEffect.
use crate::tools;
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

pub fn builtin_schemas() -> Vec<Value> {
    static S: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        serde_json::from_str(include_str!("tool_schemas.json")).expect("tool_schemas.json")
    })
    .clone()
}

/// writesWorkspace: does this call change the workspace (checkpoints, plan mode)?
pub fn writes_workspace(
    name: &str,
    input: &Value,
    sub_agent_readonly: &dyn Fn(&str) -> Option<bool>,
) -> bool {
    match name {
        "write" | "edit" | "bash" | "process_stop" | "schedule_create" | "schedule_remove"
        | "office_write" => true,
        "lsp" => input["op"] == "install",
        "task" => {
            !sub_agent_readonly(input["agent"].as_str().unwrap_or("explore")).unwrap_or(false)
        }
        n if n.starts_with("mcp_") => true,
        _ => false,
    }
}

fn bash_background(cwd: &str, command: &str) -> Value {
    let id = match crate::processes::start_process(command, cwd) {
        Ok(id) => id,
        Err(e) => return tools::error(e),
    };
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_millis(crate::processes::GRACE_MS) {
        if crate::processes::get_process(&id)
            .map(|p| p.done)
            .unwrap_or(true)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let Some(p) = crate::processes::get_process(&id) else {
        return tools::error(format!("process {id} vanished"));
    };
    let head = crate::processes::tail(&p, 20);
    let head = if head.is_empty() {
        String::new()
    } else {
        format!("\n{head}")
    };
    json!({"content":[{"type":"text","text":format!("started {}{head}", crate::processes::describe(&p))}],"isError": p.done && p.exit_code != Some(0)})
}

/// The longest a foreground `bash` call may run, whatever `timeout` it asked for. Ten minutes
/// is past any test suite or build a turn should sit through, and short of a wait that is
/// really a job (which belongs in `background: true` or a scheduled task).
pub const BASH_TIMEOUT_CAP: f64 = 600.0;

/// The timeout a foreground bash call runs with: what the model asked (default 120 s), cut to
/// the cap. A missing, zero, negative or non-finite value is the default.
pub fn bash_timeout(asked: Option<f64>) -> f64 {
    BASH_TIMEOUT_CAP.min(asked.filter(|t| t.is_finite() && *t > 0.0).unwrap_or(120.0))
}

/// Run built-in tool `name`. None: not a built-in. `abort` lets an interrupt kill a running
/// foreground bash (the flag the agent's `execute` receives).
pub fn execute(
    name: &str,
    i: &Value,
    cwd: &str,
    session_id: &str,
    abort: Option<&Arc<AtomicBool>>,
    deadline: Option<std::time::Instant>,
) -> Option<Value> {
    let s = |k: &str| i[k].as_str().unwrap_or("").to_string();
    let n = |k: &str, d: u64| {
        i[k].as_u64()
            .or_else(|| i[k].as_f64().map(|f| f as u64))
            .unwrap_or(d) as usize
    };
    Some(match name {
        "read" => tools::read_tool(cwd, &s("path"), n("offset", 1), n("limit", 2000)),
        "write" => tools::write_tool(cwd, &s("path"), &s("content")),
        "edit" => tools::edit_tool(cwd, &s("path"), &s("old"), &s("new")),
        "bash" if i["background"] == json!(true) => bash_background(cwd, &s("command")),
        "bash" => tools::bash_tool_until(
            cwd,
            &s("command"),
            // the model picks the timeout, within a ceiling: a foreground call that waits on
            // a CI run or a build for an hour is what `background: true` is for, and the cap
            // is what keeps one call from holding a turn for as long as the model asks
            bash_timeout(i["timeout"].as_f64()),
            abort,
            deadline,
        ),
        "grep" => tools::grep_tool(
            cwd,
            &s("pattern"),
            i["path"].as_str().unwrap_or("."),
            i["glob"].as_str(),
            i["ignoreCase"].as_bool().unwrap_or(false),
            n("limit", 200),
        ),
        "find" => tools::find_tool(
            cwd,
            &s("pattern"),
            i["path"].as_str().unwrap_or("."),
            n("limit", 500),
        ),
        "ls" => tools::ls_tool(cwd, i["path"].as_str().unwrap_or(".")),
        "web_search" => crate::websearch::search_tool(&s("query"), i["count"].as_u64()),
        "web_fetch" => crate::webfetch::fetch_tool(&s("url"), i["raw"].as_bool().unwrap_or(false)),
        "office_read" => crate::office::office_read_tool(
            cwd,
            &s("path"),
            i["pages"].as_str(),
            i["sheet"].as_str(),
            i["rows"].as_str(),
        ),
        "office_write" => crate::office::office_write_tool(cwd, &s("path"), &i["content"]),
        "notify" => tools::notify_tool(i["title"].as_str(), &s("text")),
        "diff" => tools::diff_tool(
            cwd,
            &i["paths"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default(),
            i["staged"].as_bool().unwrap_or(false),
        ),
        "session_search" => crate::session_search::session_search(
            &s("query"),
            n("limit", 10),
            i["cwd"].as_str(),
            session_id,
        ),
        "process_logs" => tools::process_logs_tool(&s("id"), n("lines", 50)),
        "process_stop" => tools::process_stop_tool(&s("id")),
        "process_list" => tools::process_list_tool(),
        "schedule_list" => tools::schedule_list_tool(),
        "schedule_create" => {
            match crate::scheduler::task_timeout(i) {
                Err(e) => tools::error(e),
                Ok(timeout) => tools::schedule_create_tool(
                    &s("name"), &s("every"), &s("prompt"),
                    i["mode"].as_str().unwrap_or("readonly"), cwd, timeout,
                ),
            }
        },
        "schedule_remove" => tools::schedule_remove_tool(&s("name")),
        "lsp" => crate::lsp::lsp_tool(cwd, i),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model's `timeout` is honoured up to a ceiling, not past it: a 40-minute foreground
    /// call "waiting for CI" is what holds a turn, and the ceiling is what ends it.
    #[test]
    fn the_timeout_is_cut_at_the_cap() {
        assert_eq!(BASH_TIMEOUT_CAP, 600.0);
        assert_eq!(bash_timeout(Some(2400.0)), 600.0, "an hour asked for is ten minutes got");
        assert_eq!(bash_timeout(Some(600.0)), 600.0);
        assert_eq!(bash_timeout(Some(120.0)), 120.0);
        assert_eq!(bash_timeout(Some(5.0)), 5.0);
        assert_eq!(bash_timeout(None), 120.0, "the default");
        assert_eq!(bash_timeout(Some(0.0)), 120.0, "zero is not a timeout");
        assert_eq!(bash_timeout(Some(-3.0)), 120.0);
        assert_eq!(bash_timeout(Some(f64::NAN)), 120.0);
        assert_eq!(bash_timeout(Some(f64::INFINITY)), 120.0);
    }
}
