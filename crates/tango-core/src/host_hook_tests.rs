//! One test per hook event, through the real bus (`HostBus::emit`) with a hook that really
//! runs: it records the JSON it was given on stdin, then behaves as the test wants (exit 2,
//! or a JSON answer). Each test checks the three things that make an event: the hook is
//! fired for that event with that event's payload, and what the bus does with the answer
//! (veto, context, nothing). A child module of `host`: it builds the bus by struct literal,
//! so `~/.tango/plugins` is never read and nothing else on the machine matters.
//!
//! A hook runs under `sh` on Unix and PowerShell on Windows, so the fixture writes each hook's
//! answer (its stdout, its stderr, its exit code) to files and builds a command for the host's
//! shell that reads stdin to a file and prints them: no shell syntax of its own to port.
//! `hook-guard`
//! counts an event as covered when a test here names it; docs/reference.md "Adding a hook event".
//! Test names start with the event they cover, so they are not snake_case.
#![allow(non_snake_case)]

use super::*;
use crate::hooks::parse_hook_entries;
use std::path::PathBuf;

const SESSION: &str = "11111111-1111-1111-1111-111111111111";

/// A fresh session directory and a bus over it; `record(then)` is a hook command that writes
/// what it received to `received.json` and then runs `then`.
struct Fixture {
    dir: PathBuf,
    store: Shared<SessionStore>,
    inbox: Shared<Inbox>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("tango-hook-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(Mutex::new(
            SessionStore::create(
                &dir,
                &dir.to_string_lossy().into_owned(),
                None,
                Some(SESSION),
                None,
                None,
            )
            .unwrap(),
        ));
        Fixture {
            dir,
            store,
            inbox: Arc::new(Mutex::new(Inbox::default())),
        }
    }
    fn quoted(&self, name: &str) -> String {
        format!("'{}'", self.dir.join(name).display())
    }
    /// A hook command: keep the payload, then print `out` on stdout and `err` on stderr and
    /// exit with `code` (0 keeps the turn going, 2 acts on the event).
    fn record(&self, out: &str, err: &str, code: i32) -> String {
        for (name, text) in [("answer.txt", out), ("err.txt", err)] {
            if !text.is_empty() {
                std::fs::write(self.dir.join(name), text).unwrap();
            }
        }
        let (recv, answer, errs) = (
            self.quoted("received.json"),
            self.quoted("answer.txt"),
            self.quoted("err.txt"),
        );
        if cfg!(windows) {
            // a Windows hook gets its payload as a file the environment names (hooks.rs
            // hook_stdin), not on stdin
            let mut cmd = format!(
                "[IO.File]::WriteAllText({recv}, [IO.File]::ReadAllText($env:TANGO_HOOK_STDIN))"
            );
            if !out.is_empty() {
                cmd.push_str(&format!("; [Console]::Out.Write([IO.File]::ReadAllText({answer}))"));
            }
            if !err.is_empty() {
                cmd.push_str(&format!("; [Console]::Error.Write([IO.File]::ReadAllText({errs}))"));
            }
            if code != 0 {
                cmd.push_str(&format!("; exit {code}"));
            }
            cmd
        } else {
            let mut cmd = format!("cat > {recv}");
            if !out.is_empty() {
                cmd.push_str(&format!("; cat {answer}"));
            }
            if !err.is_empty() {
                cmd.push_str(&format!("; cat {errs} >&2"));
            }
            if code != 0 {
                cmd.push_str(&format!("; exit {code}"));
            }
            cmd
        }
    }
    /// A hook that answers `out` (a JSON object, usually) and exits 0.
    fn say(&self, out: &str) -> String {
        self.record(out, "", 0)
    }
    /// A hook that refuses with `reason` on stderr and exit 2.
    fn refuse(&self, reason: &str) -> String {
        self.record("", reason, 2)
    }
    /// A hook command that only counts its runs (for "fired once", "not fired").
    fn count(&self) -> String {
        let file = self.quoted("count");
        if cfg!(windows) {
            format!("[IO.File]::AppendAllText({file}, 'x')")
        } else {
            format!("printf x >> {file}")
        }
    }
    /// A hook that writes the project directory it was given to `out`.
    fn project_dir(&self, out: std::path::PathBuf) -> String {
        let out = format!("'{}'", out.display());
        if cfg!(windows) {
            format!("[IO.File]::WriteAllText({out}, $env:TANGO_PROJECT_DIR)")
        } else {
            format!("printf '%s' \"$TANGO_PROJECT_DIR\" > {out}")
        }
    }
    fn received(&self) -> Value {
        std::fs::read_to_string(self.dir.join("received.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }
    fn runs(&self) -> usize {
        std::fs::read_to_string(self.dir.join("count"))
            .map(|s| s.len())
            .unwrap_or(0)
    }
    /// A bus whose hooks are `{"Event": [entries]}` and nothing else (no gate rules, no checkpoints).
    fn bus(&self, hooks: Value) -> HostBus {
        let mut map: BTreeMap<String, Vec<HookCommand>> = BTreeMap::new();
        for (ev, entries) in hooks.as_object().expect("hooks: an object") {
            let cmds = parse_hook_entries(entries);
            assert!(
                !cmds.is_empty(),
                "{ev}: the test's hook entries parse to nothing"
            );
            map.insert(ev.clone(), cmds);
        }
        HostBus {
            hooks: map,
            before_chain: vec![],
            after_chain: vec![],
            perm: Arc::new(Mutex::new(PermState::new("auto"))),
            live: Arc::new(Mutex::new(crate::agent::Live {
                model: json!({}),
                cwd: self.dir.to_string_lossy().into_owned(),
                effort: None,
                system_suffix: None,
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
                chain: vec![],
                group: None,
                skipped: Arc::new(Mutex::new(Vec::new())),
            })),
            inbox: self.inbox.clone(),
            store: self.store.clone(),
            project_dir: Some("/project".into()),
            resumed: false,
            sub_readonly: None,
            checkpoints: false,
            lsp_diagnostics: false,
            sub_agents: vec![],
            listeners: vec![],
            on_diagnostics: None,
            abort: None,
            session_started: false,
            cp_armed: false,
            cp_dirty: false,
        }
    }
    /// The context the hooks added through `additionalContext`, as the agent will receive it.
    fn context(&self) -> Vec<String> {
        self.inbox.lock().unwrap().hook_context_snapshot()
    }
    fn cwd(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What every hook gets whatever the event: the event name and where tango runs.
fn common_fields(f: &Fixture, got: &Value, event: &str) {
    assert_eq!(got["hook_event_name"], event);
    assert_eq!(got["session_id"], SESSION);
    assert_eq!(got["cwd"], f.cwd());
}

fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect::<String>()
        })
        .unwrap_or_default()
}

/// A read-only call the gate lets through in auto mode, so a veto can only come from the hook.
fn read_call() -> Value {
    json!({"id": "c1", "name": "read", "input": {"path": "a.rs"}})
}

// ---------- tools ----------

#[test]
fn PreToolUse_gets_the_call_and_exit_2_vetoes_it() {
    let f = Fixture::new("pretooluse");
    let mut bus = f.bus(json!({"PreToolUse": [{"command": f.refuse("no rm")}]}));
    let mut p = json!({"call": read_call()});
    assert_eq!(
        bus.emit("before_tool", &mut p),
        Some(json!({"block": true, "reason": "PreToolUse hook: no rm"}))
    );
    let got = f.received();
    common_fields(&f, &got, "PreToolUse");
    assert_eq!(got["tool_name"], "read");
    assert_eq!(got["tool_input"]["path"], "a.rs");
}

#[test]
fn PreToolUse_without_a_verto_adds_its_context_and_lets_the_call_through() {
    let f = Fixture::new("pretooluse-ctx");
    let mut bus = f.bus(json!({"PreToolUse": [{"command": f.say(r#"{"additionalContext":"from hook"}"#)}]}));
    let mut p = json!({"call": read_call()});
    assert_eq!(bus.emit("before_tool", &mut p), None);
    assert_eq!(f.context(), ["from hook"]);
}

#[test]
fn PreToolUse_matcher_skips_other_tools() {
    let f = Fixture::new("pretooluse-matcher");
    let mut bus = f.bus(json!({"PreToolUse": [{"matcher": "bash", "command": f.count()}]}));
    bus.emit("before_tool", &mut json!({"call": read_call()}));
    assert_eq!(f.runs(), 0, "a `bash` matcher does not fire for read");
}

#[test]
fn PostToolUse_sees_the_result_and_its_words_join_the_tool_result() {
    let f = Fixture::new("posttooluse");
    let mut bus = f.bus(json!({"PostToolUse": [{"command": f.say(r#"{"decision":"block","reason":"note","additionalContext":"ctx"}"#)}]}));
    let mut p = json!({"call": read_call(), "result": {"content": [{"type": "text", "text": "file body"}], "isError": false}, "ms": 3});
    assert_eq!(
        bus.emit("after_tool", &mut p),
        None,
        "PostToolUse never vetoes"
    );
    let text = text_of(&p["result"]);
    assert!(text.starts_with("file body"), "{text}");
    assert!(text.contains("\n[PostToolUse hook] note"), "{text}");
    assert!(text.contains("\n[PostToolUse hook context] ctx"), "{text}");
    let got = f.received();
    common_fields(&f, &got, "PostToolUse");
    assert_eq!(
        got["tool_response"],
        json!({"text": "file body", "is_error": false})
    );
    assert_eq!(got["tool_name"], "read");
}

#[test]
fn PostToolUseFailure_fires_only_for_a_failed_call() {
    let f = Fixture::new("posttoolusefailure");
    let mut bus =
        f.bus(json!({"PostToolUseFailure": [{"command": f.refuse("fix it")}]}));
    let ok = json!({"call": read_call(), "result": {"content": [{"type": "text", "text": "fine"}], "isError": false}, "ms": 1});
    let mut p = ok.clone();
    bus.emit("after_tool", &mut p);
    assert_eq!(f.runs(), 0);
    assert!(
        f.received().is_null(),
        "a successful call does not fire PostToolUseFailure"
    );
    let mut p = json!({"call": read_call(), "result": {"content": [{"type": "text", "text": "boom"}], "isError": true}, "ms": 1});
    bus.emit("after_tool", &mut p);
    let got = f.received();
    common_fields(&f, &got, "PostToolUseFailure");
    assert_eq!(got["error"], "boom");
    assert!(
        text_of(&p["result"]).contains("\n[PostToolUseFailure hook] fix it"),
        "{}",
        text_of(&p["result"])
    );
}

// ---------- prompts and stops ----------

#[test]
fn UserPromptSubmit_exit_2_blocks_the_prompt() {
    let f = Fixture::new("userpromptsubmit");
    let mut bus =
        f.bus(json!({"UserPromptSubmit": [{"command": f.refuse("not now")}]}));
    let mut p = json!({"text": "delete everything"});
    assert_eq!(
        bus.emit("before_prompt", &mut p),
        Some(json!({"block": true, "reason": "not now"}))
    );
    let got = f.received();
    common_fields(&f, &got, "UserPromptSubmit");
    assert_eq!(got["prompt"], "delete everything");
}

#[test]
fn UserPromptSubmit_continue_false_blocks_with_its_stop_reason() {
    let f = Fixture::new("userpromptsubmit-stop");
    let mut bus = f.bus(json!({"UserPromptSubmit": [{"command": f.say(r#"{"continue":false,"stopReason":"halt"}"#)}]}));
    assert_eq!(
        bus.emit("before_prompt", &mut json!({"text": "hi"})),
        Some(json!({"block": true, "reason": "halt"}))
    );
}

#[test]
fn UserPromptSubmit_context_is_kept_for_the_turn() {
    let f = Fixture::new("userpromptsubmit-ctx");
    let mut bus = f.bus(json!({"UserPromptSubmit": [{"command": f.say(r#"{"additionalContext":"remember x"}"#)}]}));
    assert_eq!(bus.emit("before_prompt", &mut json!({"text": "hi"})), None);
    assert_eq!(f.context(), ["remember x"]);
}

#[test]
fn Stop_decision_block_sends_the_model_back_with_the_reason() {
    let f = Fixture::new("stop");
    let mut bus = f.bus(json!({"Stop": [{"command": f.say(r#"{"decision":"block","reason":"keep going"}"#)}]}));
    let mut p = json!({"message": {"role": "assistant", "content": [{"type": "text", "text": "all done"}]}, "continued": false});
    assert_eq!(
        bus.emit("before_stop", &mut p),
        Some(json!({"block": true, "reason": "keep going"}))
    );
    let got = f.received();
    common_fields(&f, &got, "Stop");
    assert_eq!(got["last_assistant_message"], "all done");
    assert_eq!(got["stop_hook_active"], false);
}

#[test]
fn Stop_exit_2_blocks_and_continue_false_alone_does_not() {
    let f = Fixture::new("stop-exit2");
    let mut bus = f.bus(json!({"Stop": [{"command": f.refuse("unfinished")}]}));
    assert_eq!(
        bus.emit(
            "before_stop",
            &mut json!({"message": {"content": []}, "continued": true})
        ),
        Some(json!({"block": true, "reason": "unfinished"}))
    );
    let f2 = Fixture::new("stop-continue");
    let mut bus =
        f2.bus(json!({"Stop": [{"command": f2.say(r#"{"continue":false}"#)}]}));
    assert_eq!(
        bus.emit(
            "before_stop",
            &mut json!({"message": {"content": []}, "continued": true})
        ),
        None,
        "at Stop only a block sends the model back"
    );
}

#[test]
fn StopFailure_reports_the_error_and_never_vetoes() {
    let f = Fixture::new("stopfailure");
    let mut bus = f.bus(json!({"StopFailure": [{"command": f.record(r#"{"additionalContext":"retry later"}"#, "no", 0)}]}));
    assert_eq!(bus.emit("error", &mut json!({"error": "HTTP 500"})), None);
    let got = f.received();
    common_fields(&f, &got, "StopFailure");
    assert_eq!(got["error"], "HTTP 500");
    assert_eq!(f.context(), ["retry later"]);
}

// ---------- session ----------

#[test]
fn SessionStart_fires_once_with_the_source() {
    let f = Fixture::new("sessionstart");
    let mut bus =
        f.bus(json!({"SessionStart": [{"command": format!("{}; {}", f.count(), f.record("", "", 0))}]}));
    bus.emit("before_prompt", &mut json!({"text": "one"}));
    bus.emit("before_prompt", &mut json!({"text": "two"}));
    assert_eq!(f.runs(), 1, "once per session, however many prompts follow");
    let got = f.received();
    common_fields(&f, &got, "SessionStart");
    assert_eq!(got["source"], "startup");
}

#[test]
fn SessionStart_says_resume_for_a_session_with_history() {
    let f = Fixture::new("sessionstart-resume");
    let mut bus = f.bus(json!({"SessionStart": [{"command": f.record("", "", 0)}]}));
    bus.resumed = true;
    bus.emit("before_prompt", &mut json!({"text": "one"}));
    assert_eq!(f.received()["source"], "resume");
}

#[test]
fn SessionEnd_gets_the_reason_and_its_matcher_is_the_reason() {
    let f = Fixture::new("sessionend");
    let mut bus = f.bus(json!({"SessionEnd": [{"matcher": "exit", "command": f.refuse("late")}]}));
    assert_eq!(
        bus.emit("session_end", &mut json!({"reason": "exit"})),
        None,
        "SessionEnd cannot veto the exit"
    );
    let got = f.received();
    common_fields(&f, &got, "SessionEnd");
    assert_eq!(got["reason"], "exit");
    let f2 = Fixture::new("sessionend-matcher");
    let mut bus = f2.bus(json!({"SessionEnd": [{"matcher": "exit", "command": f2.count()}]}));
    bus.emit("session_end", &mut json!({"reason": "startup"}));
    assert_eq!(f2.runs(), 0, "the matcher is matched against the reason");
}

// ---------- compaction and instructions ----------

#[test]
fn PreCompact_can_refuse_the_compaction() {
    let f = Fixture::new("precompact");
    let mut bus = f.bus(json!({"PreCompact": [{"matcher": "manual", "command": f.refuse("not yet")}]}));
    assert_eq!(
        bus.emit("before_compact", &mut json!({"trigger": "manual"})),
        Some(json!({"block": true, "reason": "not yet"}))
    );
    let got = f.received();
    common_fields(&f, &got, "PreCompact");
    assert_eq!(got["trigger"], "manual");
    bus.emit("before_compact", &mut json!({"trigger": "auto"}));
    assert_eq!(
        f.received()["trigger"],
        "manual",
        "a `manual` matcher does not fire for auto"
    );
}

#[test]
fn PostCompact_sees_the_summary() {
    let f = Fixture::new("postcompact");
    let mut bus = f.bus(json!({"PostCompact": [{"command": f.record(r#"{"additionalContext":"c"}"#, "ignored", 2)}]}));
    assert_eq!(
        bus.emit(
            "after_compact",
            &mut json!({"trigger": "auto", "summary": "the story so far"})
        ),
        None,
        "PostCompact cannot veto"
    );
    let got = f.received();
    common_fields(&f, &got, "PostCompact");
    assert_eq!(got["summary"], "the story so far");
    assert_eq!(got["trigger"], "auto");
}

#[test]
fn InstructionsLoaded_lists_the_files() {
    let f = Fixture::new("instructionsloaded");
    let mut bus = f.bus(json!({"InstructionsLoaded": [{"command": f.say(r#"{"additionalContext":"style: terse"}"#)}]}));
    assert_eq!(
        bus.emit(
            "instructions_loaded",
            &mut json!({"files": ["/a/AGENTS.md", "/b/AGENTS.md"]})
        ),
        None
    );
    let got = f.received();
    common_fields(&f, &got, "InstructionsLoaded");
    assert_eq!(got["files_loaded"], 2);
    assert_eq!(got["files"], json!(["/a/AGENTS.md", "/b/AGENTS.md"]));
    assert_eq!(f.context(), ["style: terse"]);
}

#[test]
fn CwdChanged_gets_both_directories() {
    let f = Fixture::new("cwdchanged");
    let mut bus = f.bus(json!({"CwdChanged": [{"command": f.say(r#"{"decision":"block","reason":"ignored","additionalContext":"new tree"}"#)}]}));
    assert_eq!(
        bus.emit(
            "cwd_changed",
            &mut json!({"oldCwd": "/old", "newCwd": "/new"})
        ),
        None,
        "CwdChanged cannot veto the change"
    );
    let got = f.received();
    common_fields(&f, &got, "CwdChanged");
    assert_eq!(got["old_cwd"], "/old");
    assert_eq!(got["new_cwd"], "/new");
    assert_eq!(f.context(), ["new tree"]);
}

// ---------- asking and sub-agents ----------

#[test]
fn Notification_carries_the_type_and_its_matcher_is_the_type() {
    let f = Fixture::new("notification");
    let mut bus = f.bus(json!({"Notification": [{"matcher": "permission_prompt", "command": f.refuse("ignored")}]}));
    assert_eq!(
        bus.emit(
            "notification",
            &mut json!({"type": "permission_prompt", "message": "tango needs your permission"})
        ),
        None
    );
    let got = f.received();
    common_fields(&f, &got, "Notification");
    assert_eq!(got["notification_type"], "permission_prompt");
    assert_eq!(got["message"], "tango needs your permission");
}

#[test]
fn SubagentStart_can_refuse_the_sub_agent() {
    let f = Fixture::new("subagentstart");
    let mut bus = f.bus(json!({"SubagentStart": [{"matcher": "subtask", "command": f.refuse("no sub-agents")}]}));
    assert_eq!(
        bus.emit(
            "subagent_start",
            &mut json!({"agentType": "subtask", "description": "explore the repo"})
        ),
        Some(json!({"block": true, "reason": "no sub-agents"}))
    );
    let got = f.received();
    common_fields(&f, &got, "SubagentStart");
    assert_eq!(got["agent_type"], "subtask");
    assert_eq!(got["description"], "explore the repo");
}

#[test]
fn SubagentStop_reports_how_the_sub_agent_ended() {
    let f = Fixture::new("subagentstop");
    let mut bus = f.bus(json!({"SubagentStop": [{"matcher": "subtask", "command": f.refuse("ignored")}]}));
    assert_eq!(bus.emit("subagent_stop", &mut json!({"agentType": "subtask", "description": "explore the repo", "taskId": "t1", "success": false, "status": "failed"})), None);
    let got = f.received();
    common_fields(&f, &got, "SubagentStop");
    assert_eq!(got["agent_type"], "subtask");
    assert_eq!(got["task_id"], "t1");
    assert_eq!(got["success"], false);
    assert_eq!(got["status"], "failed");
}

#[test]
fn TaskCreated_continue_false_refuses_the_background_task() {
    let f = Fixture::new("taskcreated");
    let mut bus = f.bus(json!({"TaskCreated": [{"matcher": "bg", "command": f.say(r#"{"continue":false,"stopReason":"cap reached"}"#)}]}));
    assert_eq!(
        bus.emit(
            "task_created",
            &mut json!({"agentType": "bg", "description": "run the tests"})
        ),
        Some(json!({"block": true, "reason": "cap reached"}))
    );
    let got = f.received();
    common_fields(&f, &got, "TaskCreated");
    assert_eq!(got["agent_type"], "bg");
    assert_eq!(got["description"], "run the tests");
}

#[test]
fn TaskCompleted_reports_the_finished_background_task() {
    let f = Fixture::new("taskcompleted");
    let mut bus = f.bus(json!({"TaskCompleted": [{"matcher": "bg", "command": f.say(r#"{"additionalContext":"bg done"}"#)}]}));
    assert_eq!(bus.emit("task_completed", &mut json!({"agentType": "bg", "description": "run the tests", "taskId": "b7", "success": true, "status": "done"})), None);
    let got = f.received();
    common_fields(&f, &got, "TaskCompleted");
    assert_eq!(got["agent_type"], "bg");
    assert_eq!(got["task_id"], "b7");
    assert_eq!(got["success"], true);
    assert_eq!(got["status"], "done");
    assert_eq!(f.context(), ["bg done"]);
}

// ---------- the list itself ----------

#[test]
fn every_hook_event_has_a_test_here_and_vice_versa() {
    let here = include_str!("host_hook_tests.rs");
    let missing: Vec<&str> = crate::hooks::HOOK_EVENTS
        .iter()
        .copied()
        .filter(|ev| !here.contains(&format!("fn {ev}_")))
        .collect();
    assert!(
        missing.is_empty(),
        "hook events without a test in this file: {missing:?}"
    );
    let src = include_str!("host.rs");
    for ev in crate::hooks::HOOK_EVENTS {
        assert!(
            src.contains(&format!("\"{ev}\"")),
            "{ev} is declared but the bus never fires it"
        );
    }
}

/// A hook runs with `TANGO_PROJECT_DIR` in its environment: the project root tango was started in.
#[test]
fn hooks_run_with_the_project_directory_in_their_environment() {
    let f = Fixture::new("projectdir");
    let out = f.dir.join("projectdir.txt");
    let mut bus = f.bus(json!({"CwdChanged": [{"command": f.project_dir(out.clone())}]}));
    bus.emit(
        "cwd_changed",
        &mut json!({"oldCwd": "/old", "newCwd": "/new"}),
    );
    assert_eq!(
        std::fs::read_to_string(&out).unwrap_or_default(),
        "/project",
        "the bus hands its project directory to the hook as it was given"
    );
}
