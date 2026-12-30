//! The built-in tool set (host.ts buildTools): schemas from tool_schemas.json (generated from
//! the TS registry by scripts/gen-tool-schemas.mjs), dispatch by name, and writeEffect.
use crate::tools;
use serde_json::{json, Value};
use std::collections::BTreeMap;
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

/// The `resourceKind` / `dependsOn` pair a background bash call carries. Absent (or JSON null)
/// means the defaults (`job`, no dependencies); a non-string `resourceKind` or a non-array
/// `dependsOn` is refused here, before any spawn — a wrong value must never start a process.
fn bash_resource_args(i: &Value) -> Result<(String, Vec<String>), String> {
    let kind = match i["resourceKind"].as_str() {
        Some(k) => k.to_string(),
        None => {
            if i["resourceKind"].is_null() {
                "job".to_string()
            } else {
                return Err(
                    "bash: resourceKind must be one of job, service, watcher, persistent".into(),
                );
            }
        }
    };
    let deps = match i["dependsOn"].as_array() {
        Some(a) => a
            .iter()
            .map(|d| d.as_str().unwrap_or_default().to_string())
            .collect::<Vec<String>>(),
        None => {
            if i["dependsOn"].is_null() {
                Vec::new()
            } else {
                return Err("bash: dependsOn must be an array of process ids".into());
            }
        }
    };
    Ok((kind, deps))
}

/// `bash` with `background: true`: the resource-aware start path. `resourceKind` and
/// `dependsOn` ride on the same call (the model never needs a separate tool to say what a
/// background process is); the validation of both happens before the spawn.
fn bash_background_resource(
    cwd: &str,
    command: &str,
    on_complete: &str,
    i: &Value,
    extra_env: &BTreeMap<String, String>,
) -> Value {
    let (kind, deps) = match bash_resource_args(i) {
        Ok(v) => v,
        Err(e) => return tools::error(e),
    };
    let id = match crate::processes::start_process_with_resource_env(
        command,
        cwd,
        &kind,
        on_complete,
        &deps,
        extra_env,
    ) {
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
    execute_with_env(name, i, cwd, session_id, abort, deadline, &BTreeMap::new())
}

/// [`execute`] with per-agent extra environment for child processes (the task agent's Toolset).
pub fn execute_with_env(
    name: &str,
    i: &Value,
    cwd: &str,
    session_id: &str,
    abort: Option<&Arc<AtomicBool>>,
    deadline: Option<std::time::Instant>,
    extra_env: &BTreeMap<String, String>,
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
        "bash" if i["background"] == json!(true) => bash_background_resource(
            cwd,
            &s("command"),
            // absent (or JSON null) means the default; anything else goes through as given so
            // an invalid policy — a wrong string or a non-string — is refused before any spawn
            i["onComplete"].as_str().unwrap_or(if i["onComplete"].is_null() {
                "continue"
            } else {
                ""
            }),
            i,
            extra_env,
        ),
        "bash" => tools::bash_tool_until_with_env(
            cwd,
            &s("command"),
            // the model picks the timeout, within a ceiling: a foreground call that waits on
            // a CI run or a build for an hour is what `background: true` is for, and the cap
            // is what keeps one call from holding a turn for as long as the model asks
            bash_timeout(i["timeout"].as_f64()),
            abort,
            deadline,
            extra_env,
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

    /// The schema the model sees names `onComplete` with the two policies the handler accepts.
    #[test]
    fn the_bash_schema_lists_on_complete() {
        let schemas = builtin_schemas();
        let bash = schemas
            .iter()
            .find(|t| t["name"] == "bash")
            .expect("bash schema");
        let oc = &bash["input"]["properties"]["onComplete"];
        assert_eq!(oc["type"], "string");
        assert_eq!(oc["enum"], json!(["notify", "continue"]));
        let desc = oc["description"].as_str().expect("onComplete description");
        assert!(desc.contains("Default: continue"), "{desc}");
    }

    /// `background: true` + `onComplete` through the real dispatch: the value lands on the
    /// process row, an absent one is `continue`, and an invalid one is a tool error that starts
    /// nothing. `sleep` keeps the rows from finishing before the assertions read them.
    #[test]
    fn background_bash_on_complete_policy_through_the_tool() {
        let _table = crate::processes::TEST_TABLE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::processes::reset();
        let call = |args: Value| {
            execute("bash", &args, ".", "s", None, None).expect("bash is a built-in")
        };

        let r = call(json!({"command": "sleep 5", "background": true, "onComplete": "notify"}));
        assert_ne!(r["isError"], json!(true), "{r}");
        let text = r["content"][0]["text"].as_str().expect("text");
        let id = text
            .strip_prefix("started p")
            .and_then(|rest| rest.split_whitespace().next())
            .map(|n| format!("p{n}"))
            .unwrap_or_else(|| panic!("started line names the process: {text}"));
        assert_eq!(
            crate::processes::get_process(&id).expect("row").on_complete,
            "notify"
        );

        let r = call(json!({"command": "sleep 5", "background": true}));
        assert_ne!(r["isError"], json!(true), "{r}");
        let text = r["content"][0]["text"].as_str().expect("text");
        let id2 = format!(
            "p{}",
            text.strip_prefix("started p")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or_else(|| panic!("started line names the process: {text}"))
        );
        assert_eq!(
            crate::processes::get_process(&id2).expect("row").on_complete,
            "continue",
            "an absent onComplete defaults to continue"
        );

        let before = crate::processes::list_processes().len();
        let r = call(json!({"command": "sleep 5", "background": true, "onComplete": "loud"}));
        assert_eq!(r["isError"], json!(true), "{r}");
        assert_eq!(
            r["content"][0]["text"],
            "bash: onComplete must be notify or continue"
        );
        // a non-string policy is refused the same way, not silently treated as the default
        let r = call(json!({"command": "sleep 5", "background": true, "onComplete": 5}));
        assert_eq!(r["isError"], json!(true), "{r}");
        assert_eq!(
            r["content"][0]["text"],
            "bash: onComplete must be notify or continue"
        );
        assert_eq!(
            crate::processes::list_processes().len(),
            before,
            "an invalid policy starts no process"
        );
        crate::processes::reset();
    }

    /// The schema the model sees names `resourceKind` and `dependsOn` on the bash tool.
    #[test]
    fn the_bash_schema_lists_resource_kind_and_depends_on() {
        let schemas = builtin_schemas();
        let bash = schemas
            .iter()
            .find(|t| t["name"] == "bash")
            .expect("bash schema");
        let rk = &bash["input"]["properties"]["resourceKind"];
        assert_eq!(rk["type"], "string");
        assert_eq!(
            rk["enum"],
            json!(["job", "service", "watcher", "persistent"]),
            "the schema lists the four classes"
        );
        let deps = &bash["input"]["properties"]["dependsOn"];
        assert_eq!(deps["type"], "array");
        assert_eq!(deps["items"]["type"], "string");
    }

    /// `resourceKind` / `dependsOn` through the real dispatch: the values land on the process
    /// row, an absent pair is the default (`job`, no dependencies), and an invalid value is a
    /// tool error that starts nothing.
    #[test]
    fn background_bash_resource_kind_through_the_tool() {
        let _table = crate::processes::TEST_TABLE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::processes::reset();
        let call = |args: Value| {
            execute("bash", &args, ".", "s", None, None).expect("bash is a built-in")
        };
        let started_id = |r: &Value| -> String {
            let text = r["content"][0]["text"].as_str().expect("text");
            format!(
                "p{}",
                text.strip_prefix("started p")
                    .and_then(|rest| rest.split_whitespace().next())
                    .unwrap_or_else(|| panic!("started line names the process: {text}"))
            )
        };

        // a service with a dependency: the row and the ownership record carry both
        let dep = call(json!({"command": "exit 0", "background": true}));
        assert_ne!(dep["isError"], json!(true), "{dep}");
        let dep_id = started_id(&dep);
        let r = call(json!({
            "command": "sleep 5",
            "background": true,
            "resourceKind": "service",
            "dependsOn": [dep_id]
        }));
        assert_ne!(r["isError"], json!(true), "{r}");
        let id = started_id(&r);
        let row = crate::processes::get_process(&id).expect("row");
        assert_eq!(row.resource_kind, "service");
        assert_eq!(row.depends_on, vec![dep_id.clone()]);
        assert_eq!(crate::processes::resource_kind(&id), "service");
        assert!(crate::processes::is_owned_resource(&id));

        // absent pair: the default job, no dependencies
        let r = call(json!({"command": "sleep 5", "background": true}));
        assert_ne!(r["isError"], json!(true), "{r}");
        let id2 = started_id(&r);
        let row = crate::processes::get_process(&id2).expect("row");
        assert_eq!(row.resource_kind, "job");
        assert!(row.depends_on.is_empty());
        assert_eq!(crate::processes::resource_kind(&id2), "job");

        // invalid kind / dependsOn: a tool error that starts nothing
        let before = crate::processes::list_processes().len();
        let r = call(json!({"command": "sleep 5", "background": true, "resourceKind": "daemon"}));
        assert_eq!(r["isError"], json!(true), "{r}");
        assert_eq!(
            r["content"][0]["text"],
            "bash: resourceKind must be one of job, service, watcher, persistent"
        );
        let r = call(json!({"command": "sleep 5", "background": true, "resourceKind": 5}));
        assert_eq!(r["isError"], json!(true), "{r}");
        let r = call(json!({"command": "sleep 5", "background": true, "dependsOn": "p1"}));
        assert_eq!(r["isError"], json!(true), "{r}");
        assert_eq!(r["content"][0]["text"], "bash: dependsOn must be an array of process ids");
        assert_eq!(
            crate::processes::list_processes().len(),
            before,
            "an invalid resourceKind or dependsOn starts no process"
        );
        crate::processes::reset();
    }
}
