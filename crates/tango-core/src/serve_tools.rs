//! serve.ts: /loop, /snapshot, /context, /diff, git labels + commit/push, !shell, /debug zip.
use super::cmds::arg;
use super::*;

/// /loop: an interval-repeated prompt. `gen` invalidates the timer thread of an earlier loop.
#[derive(Default)]
pub struct Looper {
    pub prompt: Option<String>,
    pub every_sec: f64,
    pub gen: u64,
}

fn sha1_16(s: &str) -> String {
    super::sha1_hex(s.as_bytes())[..16].to_string()
}

fn run_git(cwd: &str, args: &[&str]) -> (Option<i32>, String, String) {
    match std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) => (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        ),
        Err(e) => (None, String::new(), e.to_string()),
    }
}

impl Serve {
    pub(super) fn stop_loop(&self) {
        let mut l = self.looper.lock().unwrap();
        l.prompt = None;
        l.gen += 1;
    }

    fn start_loop(self: &Arc<Self>, prompt: String, every: f64) {
        let gen = {
            let mut l = self.looper.lock().unwrap();
            l.gen += 1;
            l.prompt = Some(prompt);
            l.every_sec = every;
            l.gen
        };
        let sv = self.clone();
        std::thread::spawn(move || {
            let mut delay = std::time::Duration::from_millis(10);
            loop {
                std::thread::sleep(delay);
                let p = {
                    let l = sv.looper.lock().unwrap();
                    if l.gen != gen {
                        return;
                    }
                    l.prompt.clone()
                };
                let Some(p) = p else { return };
                // one tick at a time: wait for the queue to drain this tick before re-arming
                let (tx, rx) = mpsc::channel::<()>();
                sv.enqueue_prompt(json!({"cmd": "prompt", "text": p}));
                if let Some(j) = sv.jobs.lock().unwrap().as_ref() {
                    let _ = j.send(Job::Notify(tx));
                }
                let _ = rx.recv();
                delay = std::time::Duration::from_secs_f64(sv.looper.lock().unwrap().every_sec);
            }
        });
    }
}

impl Serve {
    pub(super) fn tool_cmds(self: &Arc<Self>, cmd: &Value, name: &str) -> bool {
        let cwd = self.cwd();
        match name {
            "loop" => {
                if cmd["off"] == json!(true) {
                    self.stop_loop();
                    self.ok(cmd, json!({"loop": null}));
                    return true;
                }
                let every = if cmd["everySec"].is_null() {
                    0.0
                } else {
                    cmd["everySec"]
                        .as_f64()
                        .or_else(|| cmd["everySec"].as_str().and_then(|s| s.trim().parse().ok()))
                        .unwrap_or(f64::NAN)
                };
                let prompt = arg(cmd, "prompt");
                let min: f64 = std::env::var("TANGO_TEST_LOOP_FLOOR")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(10.0);
                if crate::jsstr::trim(&prompt).is_empty() {
                    self.fail(cmd, "loop: empty prompt");
                    return true;
                }
                if !every.is_finite() || every < min {
                    self.fail(cmd, format!("loop: interval must be ≥ {}s", jsnum(min)));
                    return true;
                }
                self.start_loop(prompt.clone(), every);
                self.ok(cmd, json!({"loop": prompt, "everySec": jsnum(every)}));
            }
            "diff" => {
                let paths: Vec<String> = cmd["paths"]
                    .as_array()
                    .map(|a| a.iter().map(super::cmds::js_str).collect())
                    .unwrap_or_else(|| vec![".".into()]);
                let staged = cmd["staged"] == json!(true);
                let r = crate::tools::diff_tool(&cwd, &paths, staged);
                let out = result_text(&r["content"]);
                self.ok(cmd, json!({"diff": if out == "(no diff for those paths)" { "clean — nothing changed".to_string() } else { out }, "isError": r["isError"] == json!(true), "staged": staged}));
            }
            "context" => {
                let c = crate::context::build_context(&cwd, None);
                let lines = if c.skills.is_empty() {
                    String::new()
                } else {
                    format!("# Skills\n\nAvailable skills. When one matches the task, read its SKILL.md and follow it:\n\n{}", c.skills.iter().map(|s| format!("- {}: {} (at {}; read it before following it)", s.name, s.description, s.path)).collect::<Vec<_>>().join("\n"))
                };
                let est = |t: &str| (crate::jsstr::len16(t) as f64 / 3.5).round() as i64;
                let st = est(&lines);
                let system = (est(&c.system_prompt) - st).max(0);
                let tools = est(&Value::Array(crate::toolbox::builtin_schemas()).to_string());
                let history = self.token_estimate() as i64;
                let total = system + tools + history;
                let window = self.window().as_f64().unwrap_or(128000.0);
                self.ok(cmd, json!({"system": system, "skills": st, "tools": tools, "history": history, "total": total, "window": jsnum(window), "pct": ((total as f64 / window) * 100.0).round() as i64}));
            }
            "git_state" => {
                if run_git(&cwd, &["rev-parse", "--is-inside-work-tree"]).0 != Some(0) {
                    self.ok(cmd, json!({"inside": false, "dirty": false, "ahead": null, "branch": "", "sig": null}));
                    return true;
                }
                let status = run_git(&cwd, &["status", "--porcelain"]).1;
                let ahead = match run_git(&cwd, &["rev-list", "--count", "@{upstream}..HEAD"]) {
                    (Some(0), o, _) => json!(o.trim().parse::<u64>().unwrap_or(0)),
                    _ => Value::Null,
                };
                let branch = run_git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
                    .1
                    .trim()
                    .to_string();
                self.ok(cmd, json!({"inside": true, "dirty": !status.trim().is_empty(), "ahead": ahead, "branch": branch, "sig": sha1_16(&status)}));
            }
            "git_commit" => {
                let message = crate::jsstr::trim(&arg(cmd, "message")).to_string();
                if message.is_empty() {
                    self.fail(cmd, "commit: empty message — /commit <message>");
                    return true;
                }
                let add = run_git(&cwd, &["add", "-A"]);
                if add.0 != Some(0) {
                    self.fail(
                        cmd,
                        format!(
                            "commit: git add -A: {}",
                            crate::jsstr::take16(add.2.trim(), 300)
                        ),
                    );
                    return true;
                }
                let c = run_git(&cwd, &["commit", "-m", &message]);
                if c.0 != Some(0) {
                    let e = if c.2.is_empty() { c.1 } else { c.2 };
                    self.fail(
                        cmd,
                        format!("commit: {}", crate::jsstr::take16(e.trim(), 400)),
                    );
                    return true;
                }
                let short = run_git(&cwd, &["rev-parse", "--short", "HEAD"])
                    .1
                    .trim()
                    .to_string();
                self.ok(cmd, json!({"short": short, "message": message}));
            }
            "git_push" | "shell" => {
                let sv = self.clone();
                let cmd = cmd.clone();
                let name = name.to_string();
                std::thread::spawn(move || {
                    if name == "shell" {
                        sv.shell(&cmd, &cwd)
                    } else {
                        sv.git_push(&cmd, &cwd)
                    }
                });
            }
            "snapshot" => self.snapshot(cmd),
            "debug_zip" => self.debug_zip(cmd),
            _ => return false,
        }
        true
    }
}

impl Serve {
    fn git_push(&self, cmd: &Value, cwd: &str) {
        match std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .arg("push")
            .stdin(std::process::Stdio::null())
            .output()
        {
            Err(e) => self.fail(cmd, format!("push: {e}")),
            Ok(o) if o.status.success() => self.ok(cmd, json!({"pushed": true})),
            Ok(o) => {
                let (out, err) = (
                    String::from_utf8_lossy(&o.stdout).into_owned(),
                    String::from_utf8_lossy(&o.stderr).into_owned(),
                );
                let t = if err.is_empty() { out } else { err };
                self.fail(
                    cmd,
                    format!("push: {}", crate::jsstr::take16(t.trim(), 400)),
                );
            }
        }
    }

    /// !cmd: user-typed, no model turn and no permission gate; output + exit code come back.
    fn shell(&self, cmd: &Value, cwd: &str) {
        let command = crate::jsstr::trim(&arg(cmd, "command")).to_string();
        if command.is_empty() {
            return self.fail(cmd, "shell: empty command");
        }
        let inv = crate::shell::shell_invocation(&command, false, false);
        let mut c = std::process::Command::new(&inv.file);
        c.args(&inv.args)
            .current_dir(cwd)
            .envs(crate::env_file::child_env_at(cwd, &Default::default()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // `!cmd` is user-typed and can be anything, so it gets the same isolation as the bash tool:
        // a command that does job control must not be able to move the TUI's foreground group.
        crate::shell::detach_from_terminal(&mut c);
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                return self.fail(
                    cmd,
                    format!("shell: {}", crate::tools::node_err(&e, "spawn", &inv.file)),
                )
            }
        };
        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let pump = |r: Box<dyn std::io::Read + Send>, b: Arc<Mutex<Vec<u8>>>| {
            std::thread::spawn(move || {
                let mut r = r;
                let mut chunk = [0u8; 8192];
                while let Ok(n) = r.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    b.lock().unwrap().extend_from_slice(&chunk[..n]);
                }
            })
        };
        let t1 = pump(Box::new(child.stdout.take().unwrap()), buf.clone());
        let t2 = pump(Box::new(child.stderr.take().unwrap()), buf.clone());
        let start = std::time::Instant::now();
        let mut killed = false;
        let code = loop {
            if let Ok(Some(st)) = child.try_wait() {
                break st.code();
            }
            if start.elapsed() > std::time::Duration::from_secs(120) && !killed {
                let _ = child.kill();
                killed = true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = (t1.join(), t2.join());
        let mut out = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
        if killed {
            out.push_str("\n[killed after 120s]");
        }
        if crate::jsstr::len16(&out) > 200_000 {
            out = crate::jsstr::take16(&out, 200_000) + "\n[output truncated]";
        }
        self.ok(cmd, json!({"output": out, "code": code.unwrap_or(-1)}));
    }
}

impl Serve {
    fn snapshot(&self, cmd: &Value) {
        let base = crate::paths::tango_dir().join("snapshots");
        let me = self.st().id.clone();
        let day = 86_400_000.0;
        let action = if cmd["action"].is_null() {
            "size".to_string()
        } else {
            arg(cmd, "action")
        };
        if action == "prune" {
            let a = crate::jsstr::trim(&arg(cmd, "arg")).to_string();
            let days = a
                .strip_suffix(['d', 'D'])
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .map(|n| n.parse::<f64>().unwrap_or(0.0));
            let all = a == "all";
            let min_idle = if all {
                None
            } else {
                days.map(|d| (d * day) as i64)
            };
            let session = if all || days.is_some() || a.is_empty() {
                None
            } else {
                Some(a.as_str())
            };
            match crate::git_snapshot::prune_snapshots(
                &base,
                min_idle,
                all,
                session,
                Some(&me),
                now_ms() as i64,
            ) {
                Ok(r) => {
                    let stale = if session.is_some() || all {
                        0.0
                    } else {
                        min_idle.unwrap_or(crate::git_snapshot::STALE_SESSION_MS) as f64 / day
                    };
                    self.ok(cmd, json!({"dir": base.to_string_lossy(), "current": me, "removed": r["removed"], "freedBytes": r["freedBytes"], "kept": r["kept"], "staleDays": jsnum(stale)}));
                }
                Err(e) => self.fail(cmd, format!("snapshot prune: {e}")),
            }
            return;
        }
        if action != "size" {
            return self.fail(
                cmd,
                format!("snapshot: unknown action \"{action}\" (size | prune)"),
            );
        }
        let summaries = SessionStore::list(&sessions_dir(), true);
        let now = now_ms() as i64;
        let mut total = 0u64;
        let sessions: Vec<Value> = crate::git_snapshot::snapshot_inventory(&base)
            .iter()
            .map(|s| {
                total += s.bytes;
                let mut o = crate::git_snapshot::session_json(s);
                o["idleMs"] = json!((now - s.mtime_ms).max(0));
                if let Some(m) = summaries.iter().find(|m| m["id"] == s.id.as_str()) {
                    for k in ["cwd", "name", "topic"] {
                        if let Some(v) = m.get(k).filter(|v| !v.is_null()) {
                            o[k] = v.clone();
                        }
                    }
                }
                o
            })
            .collect();
        self.ok(cmd, json!({"dir": base.to_string_lossy(), "sessions": sessions, "totalBytes": total, "staleDays": crate::git_snapshot::STALE_SESSION_MS / 86_400_000}));
    }

    fn debug_zip(&self, cmd: &Value) {
        let cwd = self.cwd();
        let mut cfg = crate::config::load_config();
        if cfg
            .get("feishuWebhook")
            .map(|v| !v.is_null() && v != &json!("") && v != &json!(false) && v != &json!(0))
            .unwrap_or(false)
        {
            cfg["feishuWebhook"] = json!("[REDACTED]");
        }
        let sessions: Vec<Value> = SessionStore::list(&sessions_dir(), false)
            .iter()
            .map(|x| {
                let mut o = serde_json::Map::new();
                for k in ["id", "createdAt", "messages", "cwd", "name"] {
                    if let Some(v) = x.get(k).filter(|v| !v.is_null()) {
                        o.insert(k.into(), v.clone());
                    }
                }
                Value::Object(o)
            })
            .collect();
        let doctor = json!({"version": VERSION, "protocol": PROTOCOL, "node": "none (rust)", "platform": crate::jsstr::node_platform(), "cwd": cwd, "sessionId": self.st().id, "config": cfg, "sessions": sessions});
        let text = serde_json::to_string_pretty(&doctor).unwrap();
        let stamp = crate::session::iso_of(std::time::SystemTime::now())[..10].to_string();
        let tmp =
            std::env::temp_dir().join(format!("tango-debug-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::create_dir_all(&tmp);
        let dj = tmp.join("doctor.json");
        let _ = std::fs::write(&dj, &text);
        let zip = std::path::Path::new(&cwd).join(format!("tango-debug-{stamp}.zip"));
        let ok = std::process::Command::new("zip")
            .arg("-j")
            .arg("-q")
            .arg(&zip)
            .arg(&dj)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let _ = std::fs::remove_dir_all(&tmp);
        if ok {
            self.ok(cmd, json!({"path": zip.to_string_lossy(), "format": "zip"}));
        } else {
            let f = std::path::Path::new(&cwd).join(format!("tango-debug-{stamp}.json"));
            let _ = std::fs::write(&f, &text);
            self.ok(cmd, json!({"path": f.to_string_lossy(), "format": "json"}));
        }
    }
}

/// Session warming (`warming` in config): keep provider prompt caches warm between real prompts.
pub struct Warming {
    pub interval_ms: f64,
    pub duration_ms: f64,
    /// ms of the last real turn's end; -inf halts the window (cache-miss guard) until a real turn
    pub last_real_at: f64,
    pub in_flight: bool,
    pub closing: bool,
}

const WARM_TEXT: &str = "（保活）请只回复 OK，不要调用任何工具。";

impl Warming {
    pub(super) fn from_config(cfg: &Value) -> Warming {
        let w = &cfg["warming"];
        let num = |v: &Value, d: f64| {
            if v.is_null() {
                d
            } else {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    .unwrap_or(f64::NAN)
            }
        };
        let (iv, du) = match w {
            Value::Null | Value::Bool(false) => (f64::NAN, f64::NAN),
            Value::Bool(true) => (240.0, 1800.0),
            Value::Object(_) => {
                let i = if w["interval"] == "auto" || w.get("interval").is_none() {
                    240.0
                } else {
                    num(&w["interval"], 240.0)
                };
                (i, num(&w["duration"], 1800.0))
            }
            _ => (f64::NAN, f64::NAN),
        };
        let ok = iv.is_finite() && du.is_finite() && iv > 0.0 && iv < du;
        Warming {
            interval_ms: if ok { iv * 1000.0 } else { f64::NAN },
            duration_ms: if ok { du * 1000.0 } else { f64::NAN },
            last_real_at: now_ms() as f64,
            in_flight: false,
            closing: false,
        }
    }
}

impl Serve {
    /// One keep-alive on the worker: ask() rides the full context with no tools and writes
    /// nothing to the session; the response is discarded.
    ///
    /// It stays on the session model on purpose, and it is the one quiet call that must not be
    /// moved to the cheap end: what this keeps warm is *that* model's provider prompt cache, so a
    /// cheap-end keep-alive would warm a cache no round ever hits — trading a saved call for a paid
    /// cache miss on every real turn.
    pub(super) fn warm(&self, agent: &mut A) {
        let r = agent.ask_quiet(WARM_TEXT);
        static NULL: Value = Value::Null;
        let u = r.as_ref().map(|m| &m["usage"]).unwrap_or(&NULL);
        let (input, read) = (
            u["input"].as_f64().unwrap_or(0.0),
            u["cacheRead"].as_f64().unwrap_or(0.0),
        );
        let mut w = self.warming.lock().unwrap();
        w.in_flight = false;
        // cache-miss guard: reads far below input means the cache is gone — stop burning tokens
        if input > 0.0 && read * 2.0 < input {
            w.last_real_at = f64::NEG_INFINITY;
        }
    }

    pub(super) fn warming_thread(self: &Arc<Self>) {
        let sv = self.clone();
        std::thread::spawn(move || {
            let (iv, du) = {
                let w = sv.warming.lock().unwrap();
                if !w.interval_ms.is_finite() {
                    return;
                }
                (w.interval_ms, w.duration_ms)
            };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let now = now_ms() as f64;
                let fire = {
                    let mut w = sv.warming.lock().unwrap();
                    if w.closing {
                        return;
                    }
                    let idle = now - w.last_real_at;
                    if !w.in_flight
                        && !sv.flow.lock().unwrap().in_flight
                        && idle >= iv
                        && idle <= du
                    {
                        w.in_flight = true;
                        true
                    } else {
                        false
                    }
                };
                if fire {
                    if let Some(tx) = sv.jobs.lock().unwrap().as_ref() {
                        let _ = tx.send(Job::Warm);
                    }
                }
            }
        });
    }
}
