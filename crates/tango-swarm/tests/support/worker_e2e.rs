mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=test", "-c", "user.email=test@local"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn worker_process_executes_task_in_worktree_and_integrates() {
    let t = TestRoot::new("worker-e2e");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "worker delivers change",
                "autonomy": "autonomous",
                "budgetCny": 30,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker-1",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "change app.txt",
                "description": "write v1-worker into app.txt",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    assert!(wt["branch"].as_str().unwrap().starts_with("swarm/"));

    let implement_command = if cfg!(windows) {
        "(if not defined TANGO_TASK_TITLE exit /b 1) & (if not defined TANGO_TASK_DESCRIPTION exit /b 1) & echo v1-worker> app.txt"
    } else {
        "test -n \"$TANGO_TASK_TITLE\" && test -n \"$TANGO_TASK_DESCRIPTION\" && printf 'v1-worker\\n' > app.txt"
    };
    let out = Command::new(bin())
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &member_id,
            "--command",
            implement_command,
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    let worker_result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(worker_result["taskId"], task_id);
    assert_eq!(worker_result["status"], "completed");

    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(finished["task"]["status"], "completed");
    assert_eq!(finished["deliverables"].as_array().unwrap().len(), 1);
    assert_eq!(finished["deliverables"][0]["kind"], "command");
    assert!(
        finished["deliverables"][0]["refUri"]
            .as_str()
            .unwrap_or("")
            .starts_with("git:"),
        "worker should auto-commit worktree changes: {}",
        finished["deliverables"][0]
    );

    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    if let Some(results) = processed["results"].as_array() {
        for result in results {
            assert_eq!(result["status"], "merged");
        }
    }
    let branch = format!("swarm/{swarm_id}/integration");
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(queue["queue"][0]["status"], "merged");
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:app.txt")]).trim(),
        "v1-worker"
    );
    // User's working tree/main branch stay untouched.
    assert_eq!(
        std::fs::read_to_string(repo.join("app.txt")).unwrap(),
        "v0\n"
    );
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn worker_auto_provisions_worktree_and_reviewer_worker_approves_delivery() {
    let t = TestRoot::new("worker-review-e2e");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "reviewed change",
                "autonomy": "autonomous",
                "budgetCny": 30,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let implementer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "impl-1",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "reviewer",
                "name": "review-1",
                "capabilities": ["review"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "medium change requiring review",
                "description": "write v1-reviewed into app.txt",
                "risk": "medium",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    // No explicit worktree.create: the worker provisions the isolated worktree itself.
    let implement_command = if cfg!(windows) {
        "echo v1-reviewed> app.txt"
    } else {
        "printf 'v1-reviewed\\n' > app.txt"
    };
    let out = Command::new(bin())
        .args([
            "worker",
            "run",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &implementer,
            "--command",
            implement_command,
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    let delivered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(delivered["status"], "review", "{delivered}");
    let awaiting = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(awaiting["task"]["status"], "review");
    assert!(awaiting["task"]["branch"].as_str().is_some());

    // The implementer cannot pick up their own review.
    let idle = c
        .request(
            "worker.reviewAssignment",
            json!({ "swarmId": swarm_id, "memberId": implementer }),
        )
        .unwrap();
    assert!(idle["assignment"].is_null());

    let review_command = if cfg!(windows) {
        "(if not \"%TANGO_TASK_RISK%\"==\"medium\" exit /b 1) & findstr /C:\"v1-reviewed\" app.txt >nul"
    } else {
        "test \"$TANGO_TASK_RISK\" = medium && grep -q v1-reviewed app.txt"
    };
    let out = Command::new(bin())
        .args([
            "worker",
            "review",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &reviewer,
            "--command",
            review_command,
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    let reviewed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reviewed["approved"], true);
    assert_eq!(reviewed["status"], "completed");

    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(finished["task"]["status"], "completed");
    assert_eq!(finished["task"]["reviewPassed"], true);
    assert_eq!(finished["task"]["reviewedBy"], reviewer);
    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    if let Some(results) = processed["results"].as_array() {
        for result in results {
            assert_eq!(result["status"], "merged");
        }
    }
    let branch = format!("swarm/{swarm_id}/integration");
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(queue["queue"][0]["status"], "merged");
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:app.txt")]),
        "v1-reviewed"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("app.txt")).unwrap(),
        "v0\n"
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn native_agent_worker_invokes_program_with_structured_task_prompt() {
    use std::os::unix::fs::PermissionsExt;

    let t = TestRoot::new("worker-agent-e2e");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    std::fs::create_dir_all(t.config_home()).unwrap();
    for file in [
        "env",
        "models.json",
        "gateways.json",
        "config.json",
        "local-models.json",
    ] {
        std::fs::write(t.config_home().join(file), "{}\n").unwrap();
    }
    let fake_agent = t.path.join("fake-tango");
    std::fs::write(
        &fake_agent,
        "#!/bin/sh\nset -e\nprintf '%s\\n' \"$@\" > agent-args.txt\nprintf '%s\\n' \"$TANGO_HOME\" > agent-home.txt\nfor f in env models.json config.json gateways.json local-models.json; do if [ -e \"$TANGO_HOME/$f\" ] || [ -L \"$TANGO_HOME/$f\" ]; then echo leaked > agent-env-present.txt; fi; done\nprintf 'probe' > \"$TANGO_HOME/probe.txt\"\nprintf 'v-agent\\n' > app.txt\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "native agent goal",
                "autonomy": "autonomous",
                "budgetCny": 25,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "agent-1",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "agent edits app",
                "description": "change app.txt using the model",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let out = Command::new(bin())
        .args([
            "worker",
            "agent",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &member_id,
            "--program",
            fake_agent.to_str().unwrap(),
            "--model",
            "test/model",
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    let delivered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(delivered["status"], "completed");

    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(finished["task"]["status"], "completed");
    let evidence = &finished["deliverables"][0]["evidence"];
    assert!(evidence["command"].as_str().unwrap().contains("fake-tango"));
    assert!(finished["deliverables"][0]["refUri"]
        .as_str()
        .unwrap_or("")
        .starts_with("git:"));

    let branch = format!("swarm/{swarm_id}/integration");
    assert!(
        common::wait_until(
            || {
                c.request("integration.list", json!({ "swarmId": swarm_id }))
                    .map(|v| v["queue"][0]["status"] == "merged")
                    .unwrap_or(false)
            },
            std::time::Duration::from_secs(5)
        ),
        "agent delivery was not integrated"
    );
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:app.txt")]).trim(),
        "v-agent"
    );
    let argv = git(&repo, &["show", &format!("{branch}:agent-args.txt")]);
    for expected in [
        "--format",
        "json",
        "--yes",
        "--cwd",
        "--model",
        "test/model",
        "native agent goal",
        "agent edits app",
        "change app.txt using the model",
    ] {
        assert!(
            argv.contains(expected),
            "missing {expected} in agent argv: {argv}"
        );
    }
    let agent_home = git(&repo, &["show", &format!("{branch}:agent-home.txt")]);
    assert!(
        !git(&repo, &["ls-tree", "-r", "--name-only", &branch])
            .lines()
            .any(|name| name == "agent-env-present.txt"),
        "global env credentials must not be exposed to worker"
    );
    assert!(
        Path::new(&agent_home).starts_with(std::env::temp_dir()),
        "agent should use an isolated temp TANGO_HOME, got {agent_home}"
    );
    assert!(
        !t.config_home().join("probe.txt").exists(),
        "agent wrote into the user's Tango home"
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn native_agent_defaults_to_relay_and_fails_closed_without_model_proxy() {
    use std::os::unix::fs::PermissionsExt;

    let t = TestRoot::new("worker-agent-relay-denied");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    std::fs::create_dir_all(t.config_home()).unwrap();
    for file in [
        "env",
        "models.json",
        "gateways.json",
        "config.json",
        "local-models.json",
    ] {
        std::fs::write(t.config_home().join(file), "{}\n").unwrap();
    }
    let fake_agent = t.path.join("fake-relay-agent");
    // Emits one well-formed TANGO_MODEL_V1 frame, records the relayed reply, writes a
    // non-frame stdout marker, and exits 0. The Runtime has no modelProxy configured, so the
    // parent must deny the request with a generic error and fail the task even though the
    // child exited successfully.
    std::fs::write(
        &fake_agent,
        r#"#!/bin/sh
printf '%s\n' "$@" > relay-args.txt
{
  printf 'TANGO_SWARM_MODEL_STDIO=%s\n' "${TANGO_SWARM_MODEL_STDIO-unset}"
  printf 'TANGO_MEMBER_TOKEN=%s\n' "${TANGO_MEMBER_TOKEN-unset}"
  printf 'TANGO_MEMBER_SESSION_ID=%s\n' "${TANGO_MEMBER_SESSION_ID-unset}"
  printf 'TANGO_SENTINEL_SECRET=%s\n' "${TANGO_SENTINEL_SECRET-unset}"
  printf 'TANGO_HOME=%s\n' "${TANGO_HOME-unset}"
  printf 'HOME=%s\n' "${HOME-unset}"
  printf 'PATH_SET=%s\n' "$(test -n "${PATH-unset}" && printf yes || printf no)"
} > relay-env.txt
printf 'TANGO_MODEL_V1 %s\n' '{"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"ping"}]}'
IFS= read -r reply
printf '%s\n' "$reply" > relay-model-response.txt
printf 'agent-non-frame-marker\n'
printf 'v-relay\n' > app.txt
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    // Deliberately default config: no SwarmConfig `modelProxy` target configured.
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "relay denied without proxy",
                "autonomy": "autonomous",
                "budgetCny": 25,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "relay-1",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "relay task",
                "description": "try to call the model through the relay",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    let worktree = root_path.join(wt["worktreePath"].as_str().unwrap());

    // No --model supplied: the worker defaults to the native relay model.
    let out = Command::new(bin())
        .args([
            "worker",
            "agent",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &member_id,
            "--program",
            fake_agent.to_str().unwrap(),
        ])
        .env("TANGO_HOME", t.config_home())
        .env("TANGO_SENTINEL_SECRET", "must-not-reach-child")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_ne!(out.status.code(), Some(0), "{text}");
    assert!(
        !text.contains("TANGO_MODEL_V1"),
        "frame lines must not leak into worker output: {text}"
    );
    let delivered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(delivered["status"], "failed", "{delivered}");

    // Child saw the synthetic relay model and stdio flag.
    let argv = std::fs::read_to_string(worktree.join("relay-args.txt")).unwrap();
    let args: Vec<&str> = argv.lines().collect();
    let model_at = args
        .iter()
        .position(|arg| *arg == "--model")
        .unwrap_or_else(|| panic!("missing --model in relay argv: {argv}"));
    assert_eq!(args.get(model_at + 1), Some(&"swarm/runtime"), "{argv}");

    // Environment is sanitized: allowlisted essentials only, private home, no member token
    // and no inherited secret.
    let env_text = std::fs::read_to_string(worktree.join("relay-env.txt")).unwrap();
    let field = |key: &str| -> String {
        env_text
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or_else(|| panic!("missing {key} in {env_text}"))
            .to_string()
    };
    assert_eq!(field("TANGO_SWARM_MODEL_STDIO"), "1");
    assert_eq!(field("TANGO_MEMBER_TOKEN"), "unset");
    assert_eq!(field("TANGO_MEMBER_SESSION_ID"), "unset");
    assert_eq!(field("TANGO_SENTINEL_SECRET"), "unset");
    assert_eq!(field("PATH_SET"), "yes");
    let tango_home = field("TANGO_HOME");
    assert!(
        tango_home.contains("tango-swarm-agent-"),
        "expected private agent home, got {tango_home}"
    );
    assert_eq!(
        field("HOME"),
        tango_home,
        "HOME must be the private agent home"
    );

    // The child received exactly one generic error line; no RPC error details leak through.
    let reply_raw = std::fs::read_to_string(worktree.join("relay-model-response.txt")).unwrap();
    let reply: Value = serde_json::from_str(reply_raw.trim()).unwrap();
    assert_eq!(reply["error"], "swarm model relay failed", "{reply}");
    assert!(reply.get("sse").is_none(), "{reply}");
    let lowered = reply_raw.to_lowercase();
    for leaked in ["model.request", "unknown", "method", "rpc"] {
        assert!(
            !lowered.contains(leaked),
            "relay error leaked RPC detail {leaked:?}: {reply_raw}"
        );
    }
    assert!(
        std::fs::read_to_string(worktree.join("app.txt"))
            .unwrap()
            .contains("v0"),
        "the model change must not be delivered after a denied relay"
    );

    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_ne!(finished["task"]["status"], "completed", "{finished}");
    assert!(
        finished["deliverables"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(true),
        "denied relay must not record a deliverable: {finished}"
    );
    let events = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "task.failed", "limit": 20 }),
        )
        .unwrap();
    let failed = events["events"]
        .as_array()
        .and_then(|items| items.first())
        .expect("task.failed event");
    let reason = failed["payload"]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("model relay failed"),
        "task failure reason should name the relay: {reason}"
    );
    assert!(
        reason.contains("model_proxy_not_configured"),
        "the audit side keeps a safe diagnostic reason code: {reason}"
    );
    for leaked in ["model.request", "unknown method", "TANGO_MODEL_V1"] {
        assert!(
            !reason.contains(leaked),
            "failure reason leaked detail {leaked:?}: {reason}"
        );
    }

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn native_agent_relay_calls_runtime_model_proxy_end_to_end() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tango_swarm::config::ModelProxyConfig;

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        let mut end = None;
        let mut len = 0usize;
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 { break; }
            raw.extend_from_slice(&buf[..n]);
            if end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                    for line in head.lines() {
                        if let Some((name, value)) = line.split_once(':') {
                            if name.trim().eq_ignore_ascii_case("content-length") {
                                len = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(pos) = end {
                if raw.len() >= pos + len { break; }
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    let t = TestRoot::new("worker-agent-relay-ok");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    std::fs::create_dir_all(t.config_home()).unwrap();
    for file in ["env", "models.json", "gateways.json", "config.json", "local-models.json"] {
        std::fs::write(t.config_home().join(file), "{}\n").unwrap();
    }
    let fake_agent = t.path.join("fake-relay-agent");
    std::fs::write(
        &fake_agent,
        r#"#!/bin/sh
printf 'TANGO_MODEL_V1 %s\n' '{"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"relay-prompt-leaf-secret"}]}'
IFS= read -r reply
printf '%s\n' "$reply" > relay-model-response.txt
printf 'agent-non-frame-marker\n'
printf 'v-relay\n' > app.txt
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(String::new()));
    let cap = captured.clone();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let raw = read_request(&mut stream);
        *cap.lock().unwrap() = raw;
        // Keep the request open beyond the deliberately shortened initial lease. A worker that
        // does not renew synchronously at startup loses its lease before this answer arrives.
        std::thread::sleep(Duration::from_millis(3000));
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hello-e2e\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse).unwrap();
        stream.flush().unwrap();
    });
    let var = format!("TANGO_E2E_MODEL_KEY_{}", std::process::id());
    std::env::set_var(&var, "e2e-upstream-secret-xyz");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        ..SwarmConfig::default()
    };
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c.request("swarm.create", json!({
        "goal": "relay e2e", "autonomy": "autonomous", "budgetCny": 25,
        "projectRoot": repo.display().to_string(), "baseRef": "main"
    })).unwrap()["swarmId"].as_str().unwrap().to_string();
    let member_id = c.request("member.add", json!({
        "swarmId": swarm_id, "role": "implementer", "name": "relay-1", "capabilities": ["code"]
    })).unwrap()["memberId"].as_str().unwrap().to_string();
    let task_id = c.request("task.create", json!({
        "swarmId": swarm_id, "title": "relay task", "description": "call model through relay",
        "risk": "low", "requiredCapabilities": ["code"]
    })).unwrap()["taskId"].as_str().unwrap().to_string();
    let wt = c.request("worktree.create", json!({"taskId": task_id})).unwrap();
    let worktree = root_path.join(wt["worktreePath"].as_str().unwrap());
    c.request("secret.register", json!({
        "name":"provider-key","source":"environment","variable":var,"swarmId":swarm_id,
        "allowedHosts":[format!("127.0.0.1:{port}")],"injectHeader":"Authorization","injectFormat":"Bearer {value}"
    })).unwrap();

    let assignment = c
        .request(
            "worker.assignment",
            json!({"swarmId":swarm_id,"memberId":member_id}),
        )
        .unwrap()["assignment"]
        .clone();
    c.request(
        "lease.renew",
        json!({
            "leaseId":assignment["leaseId"],
            "fencingToken":assignment["fencingToken"],
            "ttlMs":2000
        }),
    )
    .unwrap();
    let out = Command::new(bin())
        .args([
            "worker", "agent", "--root", root_path.to_str().unwrap(),
            "--swarm", &swarm_id, "--member", &member_id,
            "--program", fake_agent.to_str().unwrap(),
        ])
        .env("TANGO_HOME", t.config_home())
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    let delivered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(delivered["status"], "completed", "{delivered}");
    provider.join().unwrap();
    let raw = captured.lock().unwrap().clone();
    assert!(raw.contains("Authorization: Bearer e2e-upstream-secret-xyz") || raw.contains("authorization: Bearer e2e-upstream-secret-xyz"), "{raw}");
    assert!(raw.contains("\"model\":\"provider-model\""), "{raw}");
    let reply = std::fs::read_to_string(worktree.join("relay-model-response.txt")).unwrap();
    assert!(reply.contains("hello-e2e"), "{reply}");
    assert!(!text.contains("e2e-upstream-secret-xyz"));
    assert!(!text.contains("TANGO_MODEL_V1"));
    let actions = c.request("action.list", json!({"swarmId": swarm_id})).unwrap();
    let action = &actions["actions"][0];
    assert_eq!(action["actionKind"], "model.request");
    assert_eq!(action["state"], "succeeded");
    assert!(!actions.to_string().contains("relay-prompt-leaf-secret"));
    assert!(!actions.to_string().contains("e2e-upstream-secret-xyz"));
    let events = c.request("audit.query", json!({"swarmId": swarm_id, "limit": 500})).unwrap();
    assert!(!events.to_string().contains("relay-prompt-leaf-secret"));
    assert!(!events.to_string().contains("e2e-upstream-secret-xyz"));
    let _ = c.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

#[cfg(unix)]
#[test]
fn native_agent_relay_waits_for_model_request_approval_and_dispatches_once() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tango_swarm::config::{ModelProxyConfig, RiskPolicy};

    let t = TestRoot::new("worker-agent-relay-approval");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    std::fs::create_dir_all(t.config_home()).unwrap();
    for file in [
        "env",
        "models.json",
        "gateways.json",
        "config.json",
        "local-models.json",
    ] {
        std::fs::write(t.config_home().join(file), "{}\n").unwrap();
    }
    let fake_agent = t.path.join("fake-relay-agent");
    std::fs::write(
        &fake_agent,
        r#"#!/bin/sh
printf 'TANGO_MODEL_V1 %s\n' '{"model":"swarm/runtime","stream":true,"messages":[{"role":"user","content":"approved-prompt"}]}'
IFS= read -r reply
printf '%s\n' "$reply" > relay-model-response.txt
printf 'v-approved\n' > app.txt
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(String::new()));
    let cap = captured.clone();
    let provider = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        let mut end = None;
        let mut len = 0usize;
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                    for line in head.lines() {
                        if let Some((name, value)) = line.split_once(':') {
                            if name.trim().eq_ignore_ascii_case("content-length") {
                                len = value.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(pos) = end {
                if raw.len() >= pos + len {
                    break;
                }
            }
        }
        *cap.lock().unwrap() = String::from_utf8_lossy(&raw).into_owned();
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"approved-ok\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse).unwrap();
        stream.flush().unwrap();
    });
    let var = format!("TANGO_E2E_APPROVAL_KEY_{}", std::process::id());
    std::env::set_var(&var, "approval-secret-xyz");
    let cfg = SwarmConfig {
        model_proxy: Some(ModelProxyConfig {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            secret_name: "provider-key".into(),
            model: "provider-model".into(),
            ..ModelProxyConfig::default()
        }),
        risk_policy: RiskPolicy {
            forbidden_kinds: vec![],
            require_approval_kinds: vec!["model.request".into()],
        },
        ..SwarmConfig::default()
    };
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "relay approval", "autonomy": "autonomous", "budgetCny": 25,
                "projectRoot": repo.display().to_string(), "baseRef": "main"
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c.request("member.add", json!({
        "swarmId": swarm_id, "role": "implementer", "name": "relay-approval", "capabilities": ["code"]
    })).unwrap()["memberId"].as_str().unwrap().to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id, "title": "approval task", "description": "needs approval",
                "risk": "low", "requiredCapabilities": ["code"]
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = c
        .request("worktree.create", json!({"taskId": task_id}))
        .unwrap();
    let worktree = root_path.join(wt["worktreePath"].as_str().unwrap());
    c.request("secret.register", json!({
        "name":"provider-key","source":"environment","variable":var,"swarmId":swarm_id,
        "allowedHosts":[format!("127.0.0.1:{port}")],"injectHeader":"Authorization","injectFormat":"Bearer {value}"
    })).unwrap();

    let mut child_process = Command::new(bin())
        .args([
            "worker",
            "agent",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &member_id,
            "--program",
            fake_agent.to_str().unwrap(),
        ])
        .env("TANGO_HOME", t.config_home())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Approve the pending model action once the worker's relay creates it.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut approval_id: Option<String> = None;
    while Instant::now() < deadline {
        let list = c
            .request("approval.list", json!({"swarmId": swarm_id}))
            .unwrap();
        if let Some(item) = list["approvals"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["status"] == "pending"))
        {
            approval_id = item["approvalId"].as_str().map(str::to_string);
            if approval_id.is_some() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let approval_id = approval_id.expect("worker must request model approval");
    c.request("approval.decide", json!({
        "approvalId": approval_id, "approved": true, "decidedBy": "local-user", "reason": "test approval"
    })).unwrap();
    let exited = {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child_process.try_wait().unwrap().is_some() {
                break true;
            }
            if Instant::now() >= deadline {
                let _ = child_process.kill();
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let output = child_process.wait_with_output().unwrap();
    assert!(exited, "worker did not finish after approval");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0), "{text}");
    let delivered: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(delivered["status"], "completed", "{delivered}");
    provider.join().unwrap();
    let raw = captured.lock().unwrap().clone();
    assert!(
        raw.contains("Authorization: Bearer approval-secret-xyz"),
        "{raw}"
    );
    assert!(raw.contains("\"model\":\"provider-model\""), "{raw}");
    let reply = std::fs::read_to_string(worktree.join("relay-model-response.txt")).unwrap();
    assert!(reply.contains("approved-ok"), "{reply}");
    let actions = c
        .request("action.list", json!({"swarmId": swarm_id}))
        .unwrap();
    assert_eq!(actions["actions"].as_array().unwrap().len(), 1, "{actions}");
    assert_eq!(actions["actions"][0]["state"], "succeeded", "{actions}");
    assert_eq!(
        actions["actions"][0]["actionKind"], "model.request",
        "{actions}"
    );
    let events = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    assert!(events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "approval.decided"));
    assert!(events["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "model.request_completed"));
    assert!(!events.to_string().contains("approved-prompt"));
    assert!(!events.to_string().contains("approval-secret-xyz"));
    let _ = c.request("runtime.shutdown", json!({"graceMs": 200}));
    srv.wait().unwrap();
    std::env::remove_var(&var);
}

fn run_worker_cli(
    t: &TestRoot,
    caller: &Path,
    root_path: &Path,
    mode: &str,
    swarm_id: &str,
    member_id: &str,
    command: &str,
) -> (i32, String, Value) {
    let out = Command::new(bin())
        .args([
            "worker",
            mode,
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            swarm_id,
            "--member",
            member_id,
            "--command",
            command,
        ])
        .env("TANGO_HOME", t.config_home())
        .current_dir(caller)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, json)
}

fn general_report_worker_command() -> &'static str {
    if cfg!(windows) {
        "(echo cwd=%CD%) & (echo # Research report> report.md) & (echo artifact=report.md>> report.md) & type report.md"
    } else {
        "printf 'cwd=' && pwd && printf '# Research report\\nartifact=report.md\\nverified evidence\\n' > report.md && cat report.md"
    }
}

fn general_report_review_command() -> &'static str {
    if cfg!(windows) {
        "if not exist report.md exit /b 1 & findstr /C:\"artifact=report.md\" report.md >nul"
    } else {
        "test -f report.md && grep -q 'artifact=report.md' report.md"
    }
}

fn non_git_swarm(c: &Client, goal: &str) -> (String, String, String) {
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "autonomy": "autonomous",
                "budgetCny": 20,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let implementer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "analyst",
                "name": "analyst-1",
                "capabilities": ["analysis"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "reviewer",
                "name": "reviewer-1",
                "capabilities": ["review"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    (swarm_id, implementer, reviewer)
}

#[test]
fn non_git_worker_and_reviewer_use_runtime_workspace_and_cas_report() {
    let t = TestRoot::new("worker-general-e2e");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let (swarm_id, implementer, reviewer) =
        non_git_swarm(&c, "general work research report without git");
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "write research report",
                "description": "produce a researched report in the task workspace",
                "risk": "medium",
                "requiredCapabilities": ["analysis"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, text, delivered) = run_worker_cli(
        &t,
        &caller,
        &root_path,
        "run",
        &swarm_id,
        &implementer,
        general_report_worker_command(),
    );
    assert_eq!(code, 0, "{text}");
    assert_eq!(delivered["status"], "review", "{delivered}");

    let submitted = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(submitted["task"]["status"], "review");
    assert!(submitted["task"]["branch"].is_null());
    assert!(submitted["task"]["worktreePath"].is_null());
    let attempt = submitted["task"]["attempt"].as_i64().unwrap();
    let workspace = root_path
        .join("workspaces")
        .join(&swarm_id)
        .join(&task_id)
        .join(attempt.to_string());
    assert!(workspace.is_dir(), "{}", workspace.display());
    assert!(workspace.join("report.md").is_file());
    assert!(!workspace.join(".git").exists());
    assert!(!caller.join("report.md").exists());

    let report_bytes = std::fs::read(workspace.join("report.md")).unwrap();
    let deliverables = submitted["deliverables"].as_array().unwrap();
    assert_eq!(deliverables.len(), 1, "{deliverables:?}");
    let deliverable = &deliverables[0];
    assert_eq!(deliverable["kind"], "report", "{deliverable}");
    let digest = deliverable["digest"].as_str().unwrap();
    assert_eq!(digest, tango_swarm::objects::sha256_hex(&report_bytes));
    assert_eq!(
        deliverable["refUri"].as_str().unwrap(),
        format!("cas:sha256:{digest}")
    );
    assert!(deliverable["refUri"]
        .as_str()
        .unwrap()
        .starts_with("cas:sha256:"));
    let stored = tango_swarm::objects::ObjectStore::new(&root)
        .read_verified(digest)
        .unwrap();
    assert_eq!(stored, report_bytes);
    assert_eq!(deliverable["evidence"]["report"]["source"], "report.md");

    let expected_workspace = std::fs::canonicalize(&workspace).unwrap();
    let stdout = deliverable["evidence"]["stdout"].as_str().unwrap();
    let reported_cwd = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("cwd="))
        .expect("worker command should print its cwd");
    assert_eq!(
        std::fs::canonicalize(Path::new(reported_cwd)).unwrap(),
        expected_workspace
    );

    let (code, text, reviewed) = run_worker_cli(
        &t,
        &caller,
        &root_path,
        "review",
        &swarm_id,
        &reviewer,
        general_report_review_command(),
    );
    assert_eq!(code, 0, "{text}");
    assert_eq!(reviewed["approved"], true, "{reviewed}");
    assert_eq!(reviewed["status"], "completed", "{reviewed}");
    let finished = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(finished["task"]["status"], "completed");
    assert_eq!(finished["task"]["reviewPassed"], true);
    assert_eq!(finished["task"]["reviewedBy"], reviewer);
    assert_ne!(
        finished["task"]["reviewedBy"],
        finished["task"]["assigneeMemberId"]
    );
    assert!(finished["task"]["branch"].is_null());
    assert!(finished["task"]["worktreePath"].is_null());
    let attempts = finished["attempts"].as_array().unwrap();
    assert!(attempts.iter().any(|entry| {
        entry["evidence"]["report"]["verified"] == true
            && entry["evidence"]["report"]["digest"] == digest
    }));

    assert_eq!(
        c.request("worktree.list", json!({ "swarmId": swarm_id }))
            .unwrap()["worktrees"],
        json!([])
    );
    assert_eq!(
        c.request("integration.list", json!({ "swarmId": swarm_id }))
            .unwrap()["queue"],
        json!([])
    );
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    for forbidden in [
        "worktree.created",
        "integration.queued",
        "integration.merged",
    ] {
        assert!(
            !audit["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == forbidden),
            "unexpected {forbidden}: {audit}"
        );
    }

    c.request("runtime.shutdown", json!({ "graceMs": 300 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn non_git_reviewer_rejects_report_changed_after_submission() {
    let t = TestRoot::new("worker-general-tamper");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let (swarm_id, implementer, reviewer) =
        non_git_swarm(&c, "tamper detection for reviewed report");
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "write reviewed report",
                "description": "produce an evidence-backed report",
                "risk": "medium",
                "requiredCapabilities": ["analysis"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, text, delivered) = run_worker_cli(
        &t,
        &caller,
        &root_path,
        "run",
        &swarm_id,
        &implementer,
        general_report_worker_command(),
    );
    assert_eq!(code, 0, "{text}");
    assert_eq!(delivered["status"], "review", "{delivered}");
    let submitted = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let attempt = submitted["task"]["attempt"].as_i64().unwrap();
    let workspace = root_path
        .join("workspaces")
        .join(&swarm_id)
        .join(&task_id)
        .join(attempt.to_string());
    let mut report = std::fs::read_to_string(workspace.join("report.md")).unwrap();
    report.push_str("tampered after submission\n");
    std::fs::write(workspace.join("report.md"), report).unwrap();

    let passing_command = if cfg!(windows) {
        "if not exist report.md exit /b 1"
    } else {
        "test -f report.md"
    };
    let (code, text, reviewed) = run_worker_cli(
        &t,
        &caller,
        &root_path,
        "review",
        &swarm_id,
        &reviewer,
        passing_command,
    );
    assert_eq!(code, 0, "{text}");
    assert_eq!(reviewed["approved"], false, "{reviewed}");
    assert_eq!(reviewed["status"], "rework", "{reviewed}");
    let after = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_ne!(after["task"]["status"], "completed");
    assert_eq!(after["task"]["reviewPassed"], false);
    let attempts = after["attempts"].as_array().unwrap();
    assert!(
        attempts.iter().any(|entry| {
            let evidence = &entry["evidence"];
            evidence["report"]["verified"] == false
                && evidence["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("report artifact verification failed")
        }),
        "review rejection must record report verification failure: {attempts:?}"
    );
    assert_ne!(after["task"]["reviewedBy"], implementer);
    c.request("runtime.shutdown", json!({ "graceMs": 300 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn non_git_worker_falls_back_to_meaningful_stdout_for_generic_tasks() {
    let t = TestRoot::new("worker-general-fallback");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "quick generic research note",
                "autonomy": "autonomous",
                "budgetCny": 20,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "researcher",
                "name": "researcher-1",
                "capabilities": ["research"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "summarize findings",
                "description": "answer from existing notes without producing a report file",
                "risk": "low",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let command = if cfg!(windows) {
        "echo market findings from desk research"
    } else {
        "printf 'market findings from desk research\\n'"
    };
    let (code, text, delivered) = run_worker_cli(
        &t,
        &caller,
        &root_path,
        "run",
        &swarm_id,
        &member_id,
        command,
    );
    assert_eq!(code, 0, "{text}");
    assert_eq!(delivered["status"], "completed", "{delivered}");
    let done = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let deliverables = done["deliverables"].as_array().unwrap();
    assert_eq!(deliverables.len(), 1, "{deliverables:?}");
    let deliverable = &deliverables[0];
    assert_eq!(deliverable["kind"], "report");
    assert_eq!(deliverable["evidence"]["report"]["source"], "stdout");
    let expected = "market findings from desk research";
    let digest = deliverable["digest"].as_str().unwrap();
    assert_eq!(digest, tango_swarm::objects::sha256_hex(expected.as_bytes()));
    let stored = tango_swarm::objects::ObjectStore::new(&root)
        .read_verified(digest)
        .unwrap();
    assert_eq!(stored, expected.as_bytes());
    assert!(done["task"]["branch"].is_null());
    assert!(done["task"]["worktreePath"].is_null());
    assert!(!caller.join("report.md").exists());
    c.request("runtime.shutdown", json!({ "graceMs": 300 }))
        .unwrap();
    srv.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn tui_launch_workers_runs_real_relay_and_completes_task() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use common::wait_until;

    // The test exercises the real configured modelProxy/secret/Worker/tango relay
    // path against a local deterministic OpenAI-compatible upstream.
    let has_tango = Command::new("sh").args(["-c", "command -v tango >/dev/null 2>&1"]).status().is_ok_and(|s| s.success());
    if !has_tango { eprintln!("SKIP: no tango executable on PATH"); return; }
    let t = TestRoot::new("tui-launch-real-relay");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v0\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = requests.clone();
    let provider = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline && Arc::strong_count(&seen) > 1 {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut end = None;
                    let mut len = 0usize;
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    loop {
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 { break; }
                        raw.extend_from_slice(&buf[..n]);
                        if end.is_none() {
                            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                end = Some(pos + 4);
                                for line in String::from_utf8_lossy(&raw[..pos]).lines() {
                                    if let Some((k,v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") { len = v.trim().parse().unwrap_or(0); }
                                    }
                                }
                            }
                        }
                        if end.is_some_and(|e| raw.len() >= e + len) { break; }
                    }
                    seen.lock().unwrap().push(String::from_utf8_lossy(&raw).into_owned());
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Done. No code changes needed.\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    });
    let var = format!("TANGO_TUI_MODEL_KEY_{}", std::process::id());
    std::env::set_var(&var, "tui-upstream-secret");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), json!({"swarm":{"modelProxy":{
        "url":format!("http://127.0.0.1:{port}/v1/chat/completions"),
        "secretName":"tui-model-key","model":"tui-provider-model",
        "inputPriceCnyPerMillionTokens":1.0,"outputPriceCnyPerMillionTokens":2.0,
        "maxConcurrent":1,"maxRetries":0
    }}}).to_string()).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let c = tango_swarm::client::ensure_runtime_with_binary(
        &root, &SwarmConfig::default(), Some(&home), Path::new(bin()),
    ).unwrap();
    let defined = c.request("swarm.define", json!({
        "goal":"TUI launch full delivery", "autonomy":"guarded", "budgetCny":10,
        "projectRoot":repo.display().to_string(), "baseRef":"main", "templateId":"software-delivery", "autoPlan":false,
        "acceptance":[{"text":"deliverable completed"}]
    })).unwrap();
    let mut args = json!({"autonomy":"guarded","budgetCny":10,"creationSource":"tui"});
    for key in ["goal","acceptance","projectRoot","baseRef","templateId","templateVersion","topology","maxMembers","maxConcurrency","maxAttempts","autoPlan","autoTeam","mode","tasks"] {
        if !defined["definition"][key].is_null() { args[key] = defined["definition"][key].clone(); }
    }
    let created = c.request("swarm.create", args).unwrap();
    let sid = created["swarmId"].as_str().unwrap().to_string();
    // Register the reference with the launched Swarm scope just like setup.
    // (Secret registration normally precedes launch; project already has id.)
    c.request("secret.register", json!({
        "name":"tui-model-key","source":"environment","variable":var,"swarmId":sid,
        "allowedHosts":[format!("127.0.0.1:{port}")],"injectHeader":"Authorization","injectFormat":"Bearer {value}"
    })).unwrap();
    let workers = c.request("swarm.launchWorkers", json!({"swarmId":sid})).unwrap();
    assert!(!workers["started"].as_array().unwrap().is_empty(), "{workers}");
    assert!(wait_until(|| {
        c.request("worker.diagnose", json!({"swarmId":sid})).map(|d| d["members"].as_array().unwrap().iter()
            .filter(|m| matches!(m["role"].as_str(), Some("implementer"|"tester")))
            .all(|m| m["processState"] == "running" && m["lastHeartbeatMs"].is_number())).unwrap_or(false)
    }, Duration::from_secs(8)), "workers did not start with heartbeat: {}", c.request("worker.diagnose", json!({"swarmId":sid})).unwrap());
    let task = c.request("task.create", json!({
        "swarmId":sid,"title":"TUI issued task","description":"Produce the small deliverable","requiredCapabilities":["code"],"risk":"low"
    })).unwrap()["taskId"].as_str().unwrap().to_string();
    assert!(wait_until(|| {
        c.request("task.get", json!({"taskId":task})).map(|d| d["task"]["status"] == "completed").unwrap_or(false)
    }, Duration::from_secs(25)), "task did not complete: {}", c.request("task.get", json!({"taskId":task})).unwrap());
    let detail = c.request("task.get", json!({"taskId":task})).unwrap();
    assert!(!detail["deliverables"].as_array().unwrap().is_empty(), "{detail}");
    // accept all criteria as trusted user; ready only after actual task completion.
    let swarm = c.request("swarm.get", json!({"swarmId":sid})).unwrap();
    for a in swarm["acceptanceStates"].as_array().unwrap() {
        let criterion = a["criterionId"].as_str().unwrap();
        c.request("acceptance.evaluate", json!({
            "swarmId":sid,"criterionId":criterion,"status":"satisfied","evaluatedBy":"user",
            "evidence":{"confirmedByUser":true,"acceptedBy":"tui-owner","note":"verified deliverable"}
        })).unwrap();
    }
    assert!(wait_until(|| c.request("swarm.finishPreview", json!({"swarmId":sid}))
        .map(|f| f["readyToDeliver"] == true).unwrap_or(false), Duration::from_secs(6)),
        "delivery not ready after integration: {}", c.request("swarm.finishPreview", json!({"swarmId":sid})).unwrap());
    assert!(requests.lock().unwrap().iter().any(|r| r.contains("Authorization: Bearer tui-upstream-secret")), "secret was not injected");
    let events = c.request("audit.query", json!({"swarmId":sid,"limit":500})).unwrap();
    assert!(!events.to_string().contains("tui-upstream-secret"), "secret leaked into audit");
    for member in workers["started"].as_array().unwrap() {
        c.request("worker.stop", json!({"memberId":member})).ok();
    }
    let _ = c.request("runtime.shutdown", json!({"graceMs":500}));
    drop(c);
    drop(requests);
    let _ = provider.join();
    std::env::remove_var(&var);
}
