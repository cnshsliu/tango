//! End to end: the real `tango serve`, a local fake model that calls Bash, and an interrupt.
//! Ctrl+C must end the turn at once — nothing the turn started may hold it open.
#![cfg(unix)]
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_millis(1500);

/// What the interrupt lands in, all of it the turn's own work:
/// the Bash itself; the checkpoint's git before the Bash; a UserPromptSubmit hook before the
/// model call; a PostToolUse hook behind the killed Bash.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Blocker {
    Bash,
    Checkpoint,
    PromptHook,
    PostToolHook,
}

struct Fixture {
    home: PathBuf,
    ws: PathBuf,
    bash_pid: Arc<AtomicI32>,
    hits: Arc<AtomicUsize>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let pid = self.bash_pid.load(Ordering::Relaxed);
        if pid > 1 {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = std::fs::remove_dir_all(&self.home);
        let _ = std::fs::remove_dir_all(&self.ws);
    }
}

fn which(name: &str) -> Option<PathBuf> {
    let out = Command::new("/usr/bin/which").arg(name).output().ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// An OpenAI-compatible endpoint answering from a thread: the first request calls Bash, a later
/// one ends the turn with text. `hits` counts the requests the turn managed to make.
fn fake_model(hits: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
            let mut buf = [0u8; 65536];
            let mut req = Vec::new();
            loop {
                let Ok(k) = s.read(&mut buf) else { break };
                if k == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..k]);
                let text = String::from_utf8_lossy(&req).into_owned();
                let whole = text.contains("\r\n\r\n") && {
                    let len = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| {
                            l.split(':')
                                .nth(1)
                                .unwrap_or("")
                                .trim()
                                .parse::<usize>()
                                .ok()
                        })
                        .unwrap_or(0);
                    req.len() - text.find("\r\n\r\n").unwrap() - 4 >= len
                };
                if whole {
                    break;
                }
            }
            let first = n == 1;
            let delta = if first {
                json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": "echo $$ > bash.pid; echo before-out; echo before-err >&2; sleep 30", "timeout": 60}).to_string()}}]})
            } else {
                json!({"content": "done"})
            };
            let chunk = json!({"choices": [{"delta": delta, "finish_reason": if first { "tool_calls" } else { "stop" }}]});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/v1")
}

fn running(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn start(blocker: Blocker) -> (Fixture, Child, mpsc::Receiver<Value>) {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    );
    let base = std::env::temp_dir();
    let home = base.join(format!("tango-e2e-home-{tag}"));
    let ws = base.join(format!("tango-e2e-ws-{tag}"));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let base_url = fake_model(hits.clone());
    std::fs::write(
        home.join("models.json"),
        serde_json::to_vec(&json!([{
            "id": "mock/mock", "provider": "mock", "model": "mock", "api": "openai-completions",
            "baseUrl": base_url, "apiKey": "test-key", "contextWindow": 128000, "maxTokens": 64,
            "retries": 0, "cost": {"input": 0, "output": 0}
        }]))
        .unwrap(),
    )
    .unwrap();
    let mut path = vec![
        home.join("bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    let mut hooks = json!({});
    if blocker == Blocker::Checkpoint {
        // a git whose snapshot steps are slow, as a big repository's are
        let git = which("git").expect("git");
        path.push(git.parent().unwrap().to_path_buf());
        let shim = home.join("bin").join("git");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\necho \"$1\" >> git.log\ncase \"$1\" in add|write-tree|commit-tree|update-ref) sleep 6;; esac\nexec \"{}\" \"$@\"\n",
                git.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        for a in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
        ] {
            let ok = Command::new(&git)
                .args(&a)
                .current_dir(&ws)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            assert!(ok, "git {} in the workspace", a[0]);
        }
    }
    if blocker == Blocker::PromptHook {
        hooks = json!({"UserPromptSubmit": [{"command": "sleep 6", "timeout": 30}]});
    }
    if blocker == Blocker::PostToolHook {
        hooks = json!({"PostToolUse": [{"command": "sleep 6", "timeout": 30}]});
    }
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec(&json!({
            "model": "mock/mock", "predictNext": false, "autocompact": "off", "retries": 0,
            "hooks": hooks, "mcpServers": {}, "warming": false, "lspDiagnostics": false,
            "snapshotAsk": false, "language": "en"
        }))
        .unwrap(),
    )
    .unwrap();
    // the freshly built serve by default; TANGO_SERVE_BIN names another (an installed release)
    let custom = std::env::var("TANGO_SERVE_BIN").ok();
    let serve_bin = custom.clone().unwrap_or_else(|| env!("CARGO_BIN_EXE_tango-serve").into());
    let mut child = Command::new(serve_bin)
        // the tango binary takes the subcommand; tango-serve is serve already
        .args(if custom.is_some() { ["serve"].as_slice() } else { [].as_slice() })
        .arg("--cwd")
        .arg(&ws)
        .args(["-m", "mock/mock"])
        .env_clear()
        .env("PATH", std::env::join_paths(path).unwrap())
        .env("HOME", &home)
        .env("TANGO_HOME", &home)
        .env("TANGO_MODE", "auto")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            std::fs::File::create(home.join("serve.err")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let fx = Fixture {
        home,
        ws,
        bash_pid: Arc::new(AtomicI32::new(-1)),
        hits,
    };
    (fx, child, rx)
}

fn wait_for(rx: &mpsc::Receiver<Value>, mut is: impl FnMut(&Value) -> bool, what: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        // a tick at a time: a disconnected serve must surface as an error, not hang
        let v = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(_) => panic!("timed out waiting for {what}"),
        };
        if is(&v) {
            return v;
        }
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn bash_pid(ws: &Path) -> Option<i32> {
    std::fs::read_to_string(ws.join("bash.pid"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn group_gone(pgid: i32) -> bool {
    let gone = unsafe { libc::kill(-pgid, 0) == -1 };
    gone && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Start a turn, let it reach `blocker`, interrupt, and return (elapsed to the final result,
/// the result frame, the Bash's pid when it had started).
fn interrupt_inside(blocker: Blocker) -> (Duration, Value, Option<i32>) {
    let (fx, mut serve, rx) = start(blocker);
    let ws = fx.ws.clone();
    let mut stdin = serve.stdin.take().unwrap();
    wait_for(&rx, |v| v["type"] == "hello", "hello");
    writeln!(
        stdin,
        "{}",
        json!({"id": 1, "cmd": "prompt", "text": "run the sleeper"})
    )
    .unwrap_or_else(|e| {
        panic!(
            "serve is gone: {e}; stderr: {}",
            std::fs::read_to_string(fx.home.join("serve.err")).unwrap_or_default()
        )
    });
    stdin.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let pid = loop {
        let bash = bash_pid(&ws).filter(|p| *p > 1 && alive(*p));
        if let Some(p) = bash {
            fx.bash_pid.store(p, Ordering::Relaxed);
        }
        let there = match blocker {
            Blocker::Bash | Blocker::PostToolHook => bash.is_some(),
            Blocker::Checkpoint => std::fs::read_to_string(ws.join("git.log"))
                .map(|l| l.contains("add"))
                .unwrap_or(false),
            Blocker::PromptHook => running("^sleep 6$"),
        };
        if there {
            break bash;
        }
        assert!(
            Instant::now() < deadline,
            "the turn never reached the {blocker:?} blocker"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let t0 = Instant::now();
    writeln!(stdin, "{}", json!({"cmd": "interrupt"})).unwrap();
    stdin.flush().unwrap();
    let result = wait_for(
        &rx,
        |v| v["type"] == "result" && v["id"] == 1,
        "the prompt result",
    );
    let elapsed = t0.elapsed();
    let _ = writeln!(
        stdin,
        "{}",
        json!({"id": 2, "cmd": "shutdown", "reason": "exit"})
    );
    let _ = stdin.flush();
    let _ = serve.wait();
    assert_eq!(result["data"]["stopReason"], "aborted", "{result}");
    // no request follows the interrupt; a turn interrupted inside its prompt hook makes none at all
    let calls = usize::from(blocker != Blocker::PromptHook);
    assert_eq!(
        fx.hits.load(Ordering::SeqCst),
        calls,
        "an aborted turn must not call the model again"
    );
    (elapsed, result, pid)
}

fn assert_at_once(blocker: Blocker, elapsed: Duration, pid: Option<i32>) {
    assert!(
        elapsed < BUDGET,
        "an interrupt inside {blocker:?} took {elapsed:?} to end the turn"
    );
    if let Some(p) = pid {
        let deadline = Instant::now() + BUDGET;
        while !group_gone(p) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            group_gone(p),
            "the Bash process group {p} outlived the interrupt"
        );
    }
}

/// The reported bug: a foreground Bash that will not stop, Ctrl+C does not reach it.
#[test]
fn serve_interrupt_kills_the_bash_process_group_at_once() {
    let (elapsed, _, pid) = interrupt_inside(Blocker::Bash);
    assert_at_once(Blocker::Bash, elapsed, pid);
}

#[test]
fn serve_interrupt_is_not_held_by_a_checkpoint() {
    let (elapsed, _, pid) = interrupt_inside(Blocker::Checkpoint);
    assert_at_once(Blocker::Checkpoint, elapsed, pid);
}

#[test]
fn serve_interrupt_is_not_held_by_a_prompt_hook() {
    let (elapsed, _, pid) = interrupt_inside(Blocker::PromptHook);
    assert_at_once(Blocker::PromptHook, elapsed, pid);
}

#[test]
fn serve_interrupt_is_not_held_by_a_post_tool_hook() {
    let (elapsed, _, pid) = interrupt_inside(Blocker::PostToolHook);
    assert_at_once(Blocker::PostToolHook, elapsed, pid);
}

/// What the Bash wrote before the interrupt is still reported.
#[test]
fn serve_interrupt_keeps_the_bash_output() {
    let (fx, mut serve, rx) = start(Blocker::Bash);
    let ws = fx.ws.clone();
    let mut stdin = serve.stdin.take().unwrap();
    wait_for(&rx, |v| v["type"] == "hello", "hello");
    writeln!(
        stdin,
        "{}",
        json!({"id": 1, "cmd": "prompt", "text": "run the sleeper"})
    )
    .unwrap();
    stdin.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(p) = bash_pid(&ws).filter(|p| alive(*p)) {
            fx.bash_pid.store(p, Ordering::Relaxed);
            break;
        }
        assert!(Instant::now() < deadline, "the Bash never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    writeln!(stdin, "{}", json!({"cmd": "interrupt"})).unwrap();
    stdin.flush().unwrap();
    let out = wait_for(&rx, |v| v["type"] == "tool_result", "the tool result");
    let _ = writeln!(
        stdin,
        "{}",
        json!({"id": 2, "cmd": "shutdown", "reason": "exit"})
    );
    let _ = stdin.flush();
    let _ = serve.wait();
    let text = out["output"].as_str().unwrap_or("");
    assert!(text.contains("before-out"), "{text}");
    assert!(text.contains("before-err"), "{text}");
    assert!(text.ends_with("[interrupted]"), "{text}");
    assert_eq!(out["isError"], json!(true));
}
