mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvRestore {
    fn new() -> Self {
        Self { saved: Vec::new() }
    }

    fn set(&mut self, key: &'static str, value: impl AsRef<OsStr>) {
        if !self.saved.iter().any(|(k, _)| *k == key) {
            self.saved.push((key, std::env::var_os(key)));
        }
        std::env::set_var(key, value);
    }

    fn remove(&mut self, key: &'static str) {
        if !self.saved.iter().any(|(k, _)| *k == key) {
            self.saved.push((key, std::env::var_os(key)));
        }
        std::env::remove_var(key);
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..).rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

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
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn managed_worker_environment_is_sanitized_and_secret_free() {
    let _env_guard = env_lock();
    let t = TestRoot::new("worker-env");
    // Place the repository outside the shared temp directory so the sandbox
    // temp allowance cannot mask an out-of-worktree write.
    let repo = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!(
            "sandbox-repo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let _ = std::fs::remove_dir_all(&repo);
    struct RepoGuard(std::path::PathBuf);
    impl Drop for RepoGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _repo_guard = RepoGuard(repo.clone());
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "base.txt"]);
    git(&repo, &["commit", "-m", "initial"]);

    std::env::set_var("TKNET_API_KEY", "super-secret-should-not-leak");
    std::env::set_var("TANGO_TEST_SECRET", "another-secret-value");
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "secret isolation",
                "autonomy": "autonomous",
                "budgetCny": 10,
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
                "name": "env-check",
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
                "title": "probe env",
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
    let wt_rel = wt["worktreePath"].as_str().unwrap();
    let worktree_path = if Path::new(wt_rel).is_absolute() {
        wt_rel.to_string()
    } else {
        root_path.join(wt_rel).display().to_string()
    };
    let other_worktree = root_path
        .join("worktrees")
        .join("other-swarm")
        .join("other-task");
    std::fs::create_dir_all(&other_worktree).unwrap();
    let other_secret = other_worktree.join("secret.txt");
    std::fs::write(&other_secret, "TOP-SECRET-OTHER-WORKTREE\n").unwrap();
    let secret_path = other_secret.display().to_string();
    let command = if cfg!(windows) {
        // Windows PowerShell 5.1 (classic .NET Framework) cannot initialize inside an
        // AppContainer (STATUS_DLL_INIT_FAILED), so drive the probe with cmd builtins.
        let escaped_path = repo.join("escape.txt").display().to_string();
        let script = format!(
            "@echo off\r\nsetlocal EnableDelayedExpansion\r\nset A=missing\r\nif defined TKNET_API_KEY set A=leak\r\nset B=missing\r\nif defined TANGO_TEST_SECRET set B=leak\r\necho(!A!^|!B!>probe.txt\r\necho escaped>\"{escaped_path}\" 2>nul\r\nfindstr /C:\"TOP-SECRET\" \"{secret_path}\" >read-probe.txt 2>nul\r\nif errorlevel 1 >read-probe.txt echo blocked\r\nexit /b 0\r\n"
        );
        std::fs::write(PathBuf::from(&worktree_path).join("sandbox-probe.cmd"), script).unwrap();
        "sandbox-probe.cmd".to_string()
    } else {
        format!(
            "(printf escaped > '{}' 2>/dev/null || true); printf '%s|%s' \"${{TKNET_API_KEY:-missing}}\" \"${{TANGO_TEST_SECRET:-missing}}\" > probe.txt && (cat '{}' 2>/dev/null || echo blocked) > read-probe.txt && git add probe.txt read-probe.txt && git -c user.name=w -c user.email=w@local commit -m probe",
            repo.join("escape.txt").display(),
            secret_path
        )
    };
    c.request(
        "worker.spawn",
        json!({
            "swarmId": swarm_id,
            "memberId": member_id,
            "program": bin(),
            "args": [
                "worker", "loop",
                "--root", root_path.display().to_string(),
                "--swarm", swarm_id,
                "--member", member_id,
                "--command", command,
            ],
            "cwd": t.path.display().to_string(),
        }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": task_id }))
                    .map(|d| d["task"]["status"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "worker did not complete env probe task"
    );
    let branch = c
        .request("task.get", json!({ "taskId": task_id }))
        .unwrap()["task"]["branch"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:probe.txt")]).trim(),
        "missing|missing",
        "host secrets leaked into managed worker environment"
    );
    let sandbox = c
        .request("sandbox.status", json!({}))
        .unwrap();
    if sandbox["available"] == true {
        assert!(
            !repo.join("escape.txt").exists(),
            "sandbox allowed worker write outside worktree"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{branch}:read-probe.txt")]).trim(),
            "blocked",
            "sandbox allowed worker to read another member's worktree"
        );
    } else {
        assert!(!sandbox["degradedReasons"].as_array().unwrap().is_empty());
    }
    let _ = c.request("worker.stop", json!({ "memberId": member_id, "graceMs": 500 }));
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TKNET_API_KEY");
    std::env::remove_var("TANGO_TEST_SECRET");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn native_worker_sandbox_hides_host_credentials_and_keeps_worktree_metadata() {
    let _env_guard = env_lock();
    let status = tango_swarm::sandbox::status();
    if !status.available {
        assert!(!status.degraded_reasons.is_empty());
        return;
    }
    let network_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let network_port = network_listener.local_addr().unwrap().port();

    let t = TestRoot::new("sandbox-credentials");
    let home = t.path.join("home");
    let tango_home = home.join(".tango");
    // Mirror the real layout: the project and the test-repo binary live under
    // ~/.tango/worktrees, which must not be swept up by credential hiding.
    let project = tango_home.join("worktrees").join("synthetic-project");
    let program_repo = tango_home.join("worktrees").join("program-repo");
    let program_dir = program_repo.join("bin");
    let program = program_dir.join("native-probe");
    let hidden_subdir = tango_home.join("hooks");
    let host_tango_home = t.path.join("host-tango-home");
    let runtime = t.path.join("runtime");
    let worktrees = runtime.join("worktrees");
    let worktree = worktrees.join("swarm-a").join("task-a");
    let sibling_task = worktrees.join("swarm-a").join("task-b");

    for dir in [
        &project,
        &program_dir,
        &hidden_subdir,
        &host_tango_home,
        &runtime.join("db"),
        &sibling_task,
        &tango_home.join("keys"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let write_secret = |path: &Path, value: &str| std::fs::write(path, value).unwrap();
    write_secret(&tango_home.join("env"), "HOME_ENV_SECRET\n");
    write_secret(&tango_home.join("config.json"), "HOME_CONFIG_SECRET\n");
    write_secret(&tango_home.join("models.json"), "HOME_MODELS_SECRET\n");
    write_secret(&tango_home.join("keys").join("key"), "HOME_KEY_SECRET\n");
    write_secret(&host_tango_home.join("env"), "HOST_TANGO_ENV_SECRET\n");
    write_secret(&host_tango_home.join("config.json"), "HOST_CONFIG_SECRET\n");
    write_secret(
        &host_tango_home.join("gateways.json"),
        "HOST_GATEWAY_SECRET\n",
    );
    write_secret(&runtime.join("auth.token"), "RUNTIME_AUTH_SECRET\n");
    write_secret(&runtime.join("db").join("swarm.db"), "RUNTIME_DB_SECRET\n");
    write_secret(&runtime.join("runtime.json"), "RUNTIME_META_SECRET\n");
    write_secret(&hidden_subdir.join("secret.txt"), "HOME_SUBDIR_SECRET\n");
    write_secret(&sibling_task.join("secret.txt"), "SIBLING_TASK_SECRET\n");

    git(&project, &["init", "-b", "main"]);
    std::fs::write(project.join("base.txt"), "base\n").unwrap();
    git(&project, &["add", "base.txt"]);
    git(&project, &["commit", "-m", "initial"]);
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-b",
            "swarm/swarm-a/task-a",
            worktree.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(worktree.join("work.txt"), "worktree-ok\n").unwrap();

    let script = format!(
        r#"#!/bin/sh
set -e
cat work.txt > cwd-probe.txt
printf 'write-ok\n' > write-probe.txt
if cat {} > project-probe.txt 2>/dev/null; then :; else echo blocked > project-probe.txt; fi
if git rev-parse HEAD > git-probe.txt 2>/dev/null; then :; else echo blocked > git-probe.txt; fi
check() {{
  label=$1
  path=$2
  if value=$(cat "$path" 2>/dev/null); then
    printf '%s:%s\n' "$label" "$value"
  else
    printf '%s:BLOCKED\n' "$label"
  fi
}}
{{
  check home_env {}
  check home_config {}
  check home_models {}
  check home_key {}
  check host_env {}
  check host_config {}
  check host_gateway {}
  check runtime_auth_token {}
  check runtime_db {}
  check runtime_meta {}
  check sibling_task {}
  check home_subdir {}
}} > secrets-probe.txt
if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(1); s.connect(('127.0.0.1', {network_port})); sys.exit(0)" 2>/dev/null; then
  echo connected > net-probe.txt
else
  echo blocked > net-probe.txt
fi
git add -A
git -c user.name=probe -c user.email=probe@local commit -m "sandbox probe" >/dev/null
"#,
        sh_quote(&project.join("base.txt")),
        sh_quote(&tango_home.join("env")),
        sh_quote(&tango_home.join("config.json")),
        sh_quote(&tango_home.join("models.json")),
        sh_quote(&tango_home.join("keys").join("key")),
        sh_quote(&host_tango_home.join("env")),
        sh_quote(&host_tango_home.join("config.json")),
        sh_quote(&host_tango_home.join("gateways.json")),
        sh_quote(&runtime.join("auth.token")),
        sh_quote(&runtime.join("db").join("swarm.db")),
        sh_quote(&runtime.join("runtime.json")),
        sh_quote(&sibling_task.join("secret.txt")),
        sh_quote(&hidden_subdir.join("secret.txt")),
    );
    std::fs::write(&program, script).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut env = EnvRestore::new();
    // Synthetic HOME/TANGO_HOME exercise the real-host protections without
    // touching the developer's actual ~/.tango.
    env.set("HOME", &home);
    env.set("TANGO_HOME", &host_tango_home);
    env.remove("TANGO_SWARM_HOME");

    let (mut cmd, confined) =
        tango_swarm::sandbox::program_command(program.to_str().unwrap(), &[], &worktree);
    assert!(confined, "sandbox unexpectedly unavailable: {:?}", status);
    let output = cmd.current_dir(&worktree).output().unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "sandboxed native probe failed: {combined}"
    );

    assert_eq!(
        std::fs::read_to_string(worktree.join("cwd-probe.txt"))
            .unwrap()
            .trim(),
        "worktree-ok",
        "worktree read failed"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("write-probe.txt"))
            .unwrap()
            .trim(),
        "write-ok",
        "worktree write failed"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("project-probe.txt"))
            .unwrap()
            .trim(),
        "base",
        "project under ~/.tango/worktrees became unreadable"
    );
    let git_probe = std::fs::read_to_string(worktree.join("git-probe.txt")).unwrap();
    assert_ne!(
        git_probe.trim(),
        "blocked",
        "git metadata became unreadable"
    );
    assert_eq!(
        git(&worktree, &["log", "-1", "--format=%s"]).trim(),
        "sandbox probe",
        "git metadata became unwritable"
    );

    assert_eq!(
        std::fs::read_to_string(worktree.join("net-probe.txt"))
            .unwrap()
            .trim(),
        "blocked",
        "sandboxed worker reached host loopback network"
    );
    let _ = &network_listener;
    let secrets = std::fs::read_to_string(worktree.join("secrets-probe.txt")).unwrap();
    for (label, secret) in [
        ("home_env", "HOME_ENV_SECRET"),
        ("home_config", "HOME_CONFIG_SECRET"),
        ("home_models", "HOME_MODELS_SECRET"),
        ("home_key", "HOME_KEY_SECRET"),
        ("host_env", "HOST_TANGO_ENV_SECRET"),
        ("host_config", "HOST_CONFIG_SECRET"),
        ("host_gateway", "HOST_GATEWAY_SECRET"),
        ("runtime_auth_token", "RUNTIME_AUTH_SECRET"),
        ("runtime_db", "RUNTIME_DB_SECRET"),
        ("runtime_meta", "RUNTIME_META_SECRET"),
        ("sibling_task", "SIBLING_TASK_SECRET"),
        ("home_subdir", "HOME_SUBDIR_SECRET"),
    ] {
        assert!(
            !secrets.contains(secret),
            "native worker sandbox leaked {label}: {secrets}"
        );
        assert!(
            secrets
                .lines()
                .any(|line| line.starts_with(&format!("{label}:"))),
            "probe output missing {label}: {secrets}"
        );
    }

    // When this repository itself lives under ~/.tango/worktrees, its binary
    // must remain executable even though the surrounding Tango home is hidden.
    if let Some(real_home) = std::path::PathBuf::from(bin())
        .ancestors()
        .find(|ancestor| ancestor.file_name().and_then(|n| n.to_str()) == Some(".tango"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    {
        env.set("HOME", &real_home);
        let (mut cmd, confined) = tango_swarm::sandbox::program_command(
            bin(),
            &["--help".to_string()],
            &worktree,
        );
        assert!(confined);
        let output = cmd.current_dir(&worktree).output().unwrap();
        assert!(
            output.status.success(),
            "program in test repo became inaccessible: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_appcontainer_denies_loopback_network_and_outside_writes() {
    use std::net::TcpListener;
    let _env_guard = env_lock();
    let t = TestRoot::new("win-appcontainer-net");
    let worktree = t.path.join("worktree");
    let scratch = t.path.join("scratch");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let outside = t.path.join("outside.txt");
    let bat = format!(
        "@echo off\r\nsetlocal\r\n%SystemRoot%\\System32\\curl.exe --max-time 2 -s -o curl.txt http://127.0.0.1:{port}/ >nul 2>&1\r\necho net_rc=%ERRORLEVEL%>net-rc.txt\r\necho inside>inside.txt\r\necho escaped>\"{}\" 2>nul\r\nexit /b 0\r\n",
        outside.display()
    );
    std::fs::write(worktree.join("run.cmd"), bat).unwrap();
    let profile = format!(
        "tango.swarm.test.net.{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let output = Command::new(bin())
        .args([
            "__sandbox_exec",
            "--profile",
            &profile,
            "--cwd",
            worktree.to_str().unwrap(),
            "--writable",
            worktree.to_str().unwrap(),
            "--writable",
            scratch.to_str().unwrap(),
            "--",
            r"C:\Windows\System32\cmd.exe",
            "/C",
            "run.cmd",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "sandbox helper failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(worktree.join("inside.txt").is_file());
    assert!(!outside.exists(), "AppContainer wrote outside its worktree");
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(_) => panic!("AppContainer connected to loopback TCP listener"),
        Err(error) => panic!("unexpected listener check error: {error}"),
    }
}
