//! serve.ts settings, config, trust and permission commands (the immediate lane).
use super::*;

/// `${cmd.k}` in a JS template literal: undefined when absent, null when null.
pub fn js_field(cmd: &Value, k: &str) -> String {
    cmd.get(k).map(js_str).unwrap_or_else(|| "undefined".into())
}

/// `${x}` for a JSON value.
pub fn js_str(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => js_num_str(v),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_str(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// String(cmd.x ?? '').
pub fn arg(cmd: &Value, k: &str) -> String {
    if cmd[k].is_null() {
        String::new()
    } else {
        js_str(&cmd[k])
    }
}

impl Serve {
    fn save_key(&self, k: &str, v: Option<Value>) {
        let _ = crate::config::update_config(|m| match v {
            Some(v) => {
                m.insert(k.to_string(), v);
            }
            None => {
                m.shift_remove(k);
            }
        });
    }

    /// The enum and boolean setters: (cmd, config key, reply key, allowed or None for bool, label).
    pub(super) fn setting(&self, cmd: &Value, name: &str) -> bool {
        let choice: Option<(&str, &str, &[&str], &str)> = match name {
            "set_theme" => Some(("theme", "theme", &["dark", "light", "auto"], "theme")),
            "set_clipboard" => Some((
                "clipboard",
                "clipboard",
                &["auto", "osc52", "native"],
                "clipboard",
            )),
            "set_nvim_viewer" => Some((
                "mode",
                "nvimViewer",
                &["ask", "readonly", "internal"],
                "nvim viewer mode",
            )),
            _ => None,
        };
        if let Some((field, key, allowed, label)) = choice {
            let v = arg(cmd, field);
            if !allowed.contains(&v.as_str()) {
                self.fail(
                    cmd,
                    format!(
                        "bad {label} \"{}\" ({})",
                        js_field(cmd, field),
                        allowed.join("|")
                    ),
                );
                return true;
            }
            self.save_key(key, Some(json!(v)));
            self.ok(cmd, json!({ key: v }));
            return true;
        }
        let boolean: Option<(&str, &str, &str, &str)> = match name {
            "set_bubble_fill" => Some(("fill", "bubbleFill", "fill", "bubbleFill")),
            "set_bubble" => Some(("bubble", "bubble", "bubble", "bubble")),
            "set_animations" => Some(("animations", "animations", "animations", "animations")),
            "set_ascii" => Some(("ascii", "ascii", "ascii", "ascii")),
            "set_mouse" => Some(("mouse", "mouse", "mouse", "mouse")),
            "set_snapshot_ask" => {
                Some(("snapshotAsk", "snapshotAsk", "snapshotAsk", "snapshotAsk"))
            }
            _ => None,
        };
        let Some((field, key, reply_key, label)) = boolean else {
            return false;
        };
        let Some(b) = cmd[field].as_bool() else {
            self.fail(
                cmd,
                format!(
                    "bad {label} value \"{}\" (true|false)",
                    js_field(cmd, field)
                ),
            );
            return true;
        };
        self.save_key(key, Some(json!(b)));
        self.ok(cmd, json!({ reply_key: b }));
        true
    }
}

fn goal_file(id: &str) -> std::path::PathBuf {
    crate::paths::tango_dir()
        .join("goal")
        .join(format!("{id}.json"))
}

impl Serve {
    /// Emit on the agent bus off the main thread: a running turn may hold it (a permission wait).
    pub(super) fn emit_detached(&self, name: &str, payload: Value) {
        if let Some(bus) = self.bus.lock().unwrap().clone() {
            let name = name.to_string();
            std::thread::spawn(move || {
                let mut p = payload;
                let mut b = bus;
                crate::agent::EventSink::emit(&mut b, &name, &mut p);
            });
        }
    }

    pub(super) fn persist_goal(&self) {
        let (text, max_rounds, paused, rounds, supervisor) = {
            let g = self.goal.lock().unwrap();
            (
                g.text.clone(),
                g.max_rounds,
                g.paused,
                g.rounds,
                g.supervisor.clone(),
            )
        };
        let f = goal_file(&self.st().id);
        let Some(root) = f.parent() else { return };
        let _ = std::fs::create_dir_all(root);
        let payload = json!({
            "text": text,
            "maxRounds": max_rounds,
            "paused": paused,
            "rounds": rounds,
            "supervisor": supervisor,
        });
        let bytes = (payload.to_string() + "\n").into_bytes();
        // Private atomic write outside every lock: no raw commands or secrets are stored.
        let _ = crate::background::write_atomic_private(root, &f, &bytes);
    }

    /// An external writer may set the goal file while we idle: adopt it (announce on the poll).
    pub(super) fn adopt_goal_file(&self, announce: bool) {
        let Some(raw) = std::fs::read_to_string(goal_file(&self.st().id))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        else {
            return;
        };
        if !raw.is_object() {
            return;
        }
        let text = raw["text"]
            .as_str()
            .map(crate::jsstr::trim)
            .filter(|t| !t.is_empty())
            .map(String::from);
        let mut release: Vec<String> = Vec::new();
        let mut restored_lost = false;
        let mut persist_clean = false;
        {
            let mut g = self.goal.lock().unwrap();
            let max = raw["maxRounds"]
                .as_f64()
                .filter(|n| (0.0..=50.0).contains(n))
                .map(|n| n.floor() as u32)
                .unwrap_or(g.max_rounds);
            let paused = raw["paused"] == json!(true);
            let rounds = raw["rounds"]
                .as_u64()
                .filter(|n| *n <= 100_000)
                .map(|n| n as u32)
                .unwrap_or(g.rounds);
            let has_sup = raw.get("supervisor").is_some();
            let loaded_sup = if has_sup {
                raw.get("supervisor")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<supervisor::Supervisor>(v).ok())
                    .unwrap_or_default()
            } else {
                g.supervisor.clone()
            };
            let text_changed = text != g.text;
            let sup = if text_changed || text.is_none() {
                if has_sup {
                    loaded_sup
                } else {
                    supervisor::Supervisor::default()
                }
            } else if has_sup {
                loaded_sup
            } else {
                g.supervisor.clone()
            };
            if text == g.text
                && max == g.max_rounds
                && paused == g.paused
                && rounds == g.rounds
                && sup == g.supervisor
            {
                return;
            }
            if text_changed || text.is_none() {
                release = g.supervisor.reset();
            }
            g.text = text.clone();
            g.max_rounds = max;
            g.paused = paused;
            g.rounds = rounds;
            g.supervisor = sup;
            // A restart loses the previous process table: supervised work is marked unknown and
            // must be verified; commands are never replayed automatically.
            if !announce && (g.supervisor.has_active() || !g.supervisor.unknown.is_empty()) && text.is_some() {
                g.supervisor.restart(now_ms());
                restored_lost = true;
                persist_clean = true;
            }
            // the adopted goal replaced whatever the queue was carrying: retire it
            g.gen += 1;
        }
        if !release.is_empty() {
            self.release_goal_temporary_resources(&release);
        }
        if persist_clean {
            self.persist_goal();
        }
        if restored_lost {
            self.notice(self.ui(
                "⚠ 重启前仍有后台工作未确认：已标记为未知/失败，需验证后恢复（不会自动重跑命令）",
                "⚠ Background work from before the restart is unverified: marked unknown/failed pending verification (commands are not re-run automatically)",
            ));
        }
        if announce {
            let (text, max) = {
                let g = self.goal.lock().unwrap();
                (g.text.clone(), g.max_rounds)
            };
            let t = match &text {
                Some(t) => {
                    let (zc, ec) = if max == 0 {
                        ("不限".to_string(), "unlimited".to_string())
                    } else {
                        (format!("{max} 轮"), format!("{max} rounds"))
                    };
                    self.ui(
                        &format!("● goal（外部设置）：{t} · 上限 {zc}"),
                        &format!("● goal (set externally): {t} · cap {ec}"),
                    )
                }
                None => self.ui("goal 已清除（外部）", "goal cleared (externally)"),
            };
            self.notice(t);
        }
    }

    pub(super) fn goal_cmd(&self, cmd: &Value) {
        let sub = if !cmd["text"].is_null() {
            js_field(cmd, "text")
        } else {
            arg(cmd, "op")
        };
        if ["off", "pause", "resume"].contains(&sub.as_str()) {
            let mut release: Vec<String> = Vec::new();
            {
                let mut g = self.goal.lock().unwrap();
                match sub.as_str() {
                    "off" => {
                        release = g.supervisor.reset();
                        g.text = None;
                        g.paused = false;
                        g.rounds = 0;
                    }
                    "pause" => g.paused = true,
                    _ => {
                        g.paused = false;
                        g.rounds = 0;
                        g.supervisor.resume(now_ms());
                    }
                }
                // whatever generation the queue holds, it is now stale: a queued
                // continuation is retired at the head of it instead of running on
                g.gen += 1;
            }
            // written after the change: a pause must survive /restart and resume
            self.persist_goal();
            if !release.is_empty() {
                self.release_goal_temporary_resources(&release);
            }
            let g = self.goal.lock().unwrap();
            let (state, reason, info) = supervisor::goal_supervisor_status(&g);
            return self.ok(
                cmd,
                json!({"goal": g.text, "paused": g.paused, "maxRounds": g.max_rounds,
                       "state": state, "blockedReason": reason, "supervisor": info}),
            );
        }
        if let Some(n) = sub
            .strip_prefix("max ")
            .filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
        {
            let n: f64 = n.parse().unwrap_or(f64::INFINITY);
            if n > 50.0 {
                return self.fail(cmd, "goal max: 0-50 (0 = unlimited)");
            }
            {
                let mut g = self.goal.lock().unwrap();
                g.max_rounds = n as u32;
                g.rounds = 0;
                g.paused = false;
                g.supervisor.resume(now_ms());
                g.gen += 1;
            }
            self.persist_goal();
            let g = self.goal.lock().unwrap();
            let (state, reason, info) = supervisor::goal_supervisor_status(&g);
            return self.ok(
                cmd,
                json!({"goal": g.text, "maxRounds": n as u32,
                       "state": state, "blockedReason": reason, "supervisor": info}),
            );
        }
        if crate::jsstr::trim(&sub).is_empty() {
            let g = self.goal.lock().unwrap();
            let (state, reason, info) = supervisor::goal_supervisor_status(&g);
            return self.ok(cmd, json!({"goal": g.text, "paused": g.paused, "rounds": g.rounds,
                                       "maxRounds": g.max_rounds, "state": state,
                                       "blockedReason": reason, "supervisor": info}));
        }
        let (state, reason, info, release) = {
            let mut g = self.goal.lock().unwrap();
            let release = g.supervisor.reset();
            g.text = Some(crate::jsstr::trim(&sub).to_string());
            g.rounds = 0;
            g.paused = false;
            g.gen += 1;
            let (state, reason, info) = supervisor::goal_supervisor_status(&g);
            (state, reason, info, release)
        };
        self.persist_goal();
        if !release.is_empty() {
            self.release_goal_temporary_resources(&release);
        }
        let g = self.goal.lock().unwrap();
        self.ok(cmd, json!({"goal": g.text, "state": state, "blockedReason": reason, "supervisor": info}));
    }
}

fn rule_note(rule: &str) -> &'static str {
    if rule.starts_with("tool:") {
        "always allow this tool"
    } else if rule.starts_with("path:") {
        "allow writes under this path"
    } else {
        "allow bash commands with this prefix"
    }
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(js_str).collect())
        .unwrap_or_default()
}

/// `cfg` with `rules` appended to `permissions.allow` (no duplicates, other keys kept).
pub fn with_allow_added(cfg: &Value, rules: &[String]) -> Value {
    let mut c = cfg.clone();
    c["permissions"] = json!({"allow": add_unique(&c["permissions"]["allow"], rules)});
    c
}

/// `cfg` with one rule dropped from `permissions.allow`.
pub fn with_allow_dropped(cfg: &Value, raw: &str) -> Value {
    let mut c = cfg.clone();
    let keep: Vec<String> = str_list(&c["permissions"]["allow"])
        .into_iter()
        .filter(|x| x != raw)
        .collect();
    c["permissions"] = json!({"allow": keep});
    c
}

fn add_unique(list: &Value, more: &[String]) -> Vec<String> {
    let mut out = str_list(list);
    for m in more {
        if !out.contains(m) {
            out.push(m.clone());
        }
    }
    out
}

impl Serve {
    pub(super) fn effective(&self) -> (Value, Vec<Value>, Option<Value>) {
        crate::project_config::resolve_config(&self.cwd())
    }

    /// Live rules/extra roots follow the merged config of the directory the session is in.
    pub(super) fn refresh_live_rules(&self) {
        let (c, _, _) = self.effective();
        let mut p = self.perm.lock().unwrap();
        p.rules = str_list(&c["permissions"]["allow"]);
        p.extra_dirs = str_list(&c["extraDirs"]);
    }

    /// Edit the project's personal file when there is a project, else the global config.
    fn edit_nearest(&self, f: impl FnOnce(Value) -> Value) -> Result<(String, Value), String> {
        let (_, _, project) = self.effective();
        let path = match project.as_ref().and_then(|p| p["localRoot"].as_str()) {
            Some(lr) => crate::project_config::update_local_config(lr, f)?,
            None => {
                let next = f(crate::config::load_config());
                crate::config::update_config(|m| {
                    if let Value::Object(n) = next {
                        *m = n;
                    }
                })
                .map_err(|e| e.to_string())?;
                crate::paths::tango_dir()
                    .join("config.json")
                    .to_string_lossy()
                    .into_owned()
            }
        };
        self.refresh_live_rules();
        Ok((path, self.effective().0))
    }

    /// `scope: "global"` on `permissions_add` / `permissions_remove`: the rule goes into
    /// `~/.tango/config.json`, so it holds in every directory, not only this project.
    fn global_scope(cmd: &Value) -> bool {
        arg(cmd, "scope") == "global"
    }

    fn global_file(&self) -> String {
        crate::paths::tango_dir()
            .join("config.json")
            .to_string_lossy()
            .into_owned()
    }

    fn add_rules(&self, rules: &[String]) -> Result<(String, Value), String> {
        let rules = rules.to_vec();
        self.edit_nearest(move |mut c| {
            c["permissions"] = json!({"allow": add_unique(&c["permissions"]["allow"], &rules)});
            c
        })
    }

    fn add_rules_global(&self, rules: &[String]) -> Result<String, String> {
        let rules = rules.to_vec();
        crate::config::update_config(|m| {
            if let Value::Object(n) = with_allow_added(&Value::Object(m.clone()), &rules) {
                *m = n;
            }
        })
        .map_err(|e| e.to_string())?;
        self.refresh_live_rules();
        Ok(self.global_file())
    }

    fn remove_rule_global(&self, raw: &str) -> Result<String, String> {
        crate::config::update_config(|m| {
            if let Value::Object(n) = with_allow_dropped(&Value::Object(m.clone()), raw) {
                *m = n;
            }
        })
        .map_err(|e| e.to_string())?;
        self.refresh_live_rules();
        Ok(self.global_file())
    }

    pub(super) fn add_rules_pub(&self, rules: &[String]) -> Result<String, String> {
        self.add_rules(rules).map(|(p, _)| p)
    }

    pub(super) fn ask_trust(&self) {
        let (_, sources, project) = self.effective();
        let Some(p) = project.filter(|p| p["needsTrust"] == json!(true)) else {
            return;
        };
        let files: Vec<Value> = sources
            .iter()
            .filter(|x| {
                x["scope"] != "global"
                    && x["ignored"]
                        .as_array()
                        .map(|a| a.iter().any(|i| i["why"] == "untrusted"))
                        .unwrap_or(false)
            })
            .map(|x| x["path"].clone())
            .collect();
        self.out.send(json!({"type": "trust_request", "root": p["localRoot"], "keys": p["gated"], "files": files}));
    }
}

impl Serve {
    pub(super) fn config_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "config_show" => {
                let (c, sources, project) = self.effective();
                let srcs: Vec<Value> = sources.iter().map(|x| {
                    let mut o = json!({"scope": x["scope"], "path": x["path"], "exists": x["exists"], "ignored": x["ignored"]});
                    if let Some(e) = x.get("error") { o["error"] = e.clone(); }
                    o
                }).collect();
                let path = crate::paths::tango_dir()
                    .join("config.json")
                    .to_string_lossy()
                    .into_owned();
                self.ok(cmd, json!({"config": c, "path": path, "sources": srcs, "line": crate::project_config::describe_sources(&sources, project.as_ref())}));
            }
            "trust_status" => {
                let (_, sources, project) = self.effective();
                let line = crate::project_config::describe_sources(&sources, project.as_ref());
                match project {
                    None => self.ok(cmd, json!({"root": null, "line": line})),
                    Some(p) => self.ok(cmd, json!({"root": p["localRoot"], "trusted": p.get("trusted").cloned().unwrap_or(Value::Null), "gated": p["gated"], "line": line})),
                }
            }
            "set_trust" => {
                let Some(t) = cmd["trusted"].as_bool() else {
                    self.fail(
                        cmd,
                        format!(
                            "bad trusted value \"{}\" (true|false)",
                            js_field(cmd, "trusted")
                        ),
                    );
                    return true;
                };
                let Some(p) = self.effective().2 else {
                    self.fail(cmd, "trust: 当前目录没有项目配置层（在主目录下运行？）");
                    return true;
                };
                let prev = p["trusted"] == json!(true);
                let lr = p["localRoot"].as_str().unwrap_or("");
                crate::project_config::set_trust(lr, t);
                let reload = prev != t
                    && p["gated"]
                        .as_array()
                        .map(|a| !a.is_empty())
                        .unwrap_or(false);
                self.ok(
                    cmd,
                    json!({"trusted": t, "root": lr, "gated": p["gated"], "reload": reload}),
                );
            }
            "permissions_list" => self.permissions_list(cmd),
            "permissions_add" => {
                let raw = crate::jsstr::trim(&arg(cmd, "rule")).to_string();
                let saved = crate::permissions::parse_rule(&raw).and_then(|_| {
                    if Self::global_scope(cmd) {
                        self.add_rules_global(&[raw.clone()])
                            .map(|path| (path, self.effective().0))
                    } else {
                        self.add_rules(&[raw.clone()])
                    }
                });
                match saved {
                    Ok((path, c)) => self.ok(
                        cmd,
                        json!({"allow": str_list(&c["permissions"]["allow"]), "path": path}),
                    ),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "permissions_remove" => {
                let raw = crate::jsstr::trim(&arg(cmd, "rule")).to_string();
                let removed = if Self::global_scope(cmd) {
                    self.remove_rule_global(&raw)
                } else {
                    self.permissions_remove(&raw)
                };
                match removed {
                    Ok(path) => {
                        self.refresh_live_rules();
                        self.ok(cmd, json!({"allow": str_list(&self.effective().0["permissions"]["allow"]), "path": path}))
                    }
                    Err(e) => self.fail(cmd, e),
                }
            }
            _ => return false,
        }
        true
    }

    fn permissions_list(&self, cmd: &Value) {
        let label = |s: &str| match s {
            "global" => "全局",
            "project" => "项目共享",
            _ => "个人",
        };
        let (_, sources, _) = self.effective();
        let mut scopes: Vec<(String, String)> = Vec::new();
        for src in &sources {
            let l = crate::project_config::read_layer(src["path"].as_str().unwrap_or(""));
            let untrusted = src["ignored"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .any(|i| i["key"] == "permissions" && i["why"] == "untrusted")
                })
                .unwrap_or(false);
            let sc = src["scope"].as_str().unwrap_or("");
            for rule in str_list(&l["cfg"]["permissions"]["allow"]) {
                if !scopes.iter().any(|(r, _)| *r == rule) {
                    scopes.push((
                        rule,
                        if untrusted {
                            format!("{} · 未信任，未生效", label(sc))
                        } else {
                            label(sc).to_string()
                        },
                    ));
                }
            }
        }
        let allow: Vec<Value> = scopes.into_iter().map(|(rule, scope)| json!({"rule": rule, "note": format!("[{scope}] {}", rule_note(&rule)), "scope": scope})).collect();
        self.ok(cmd, json!({"allow": allow}));
    }

    fn permissions_remove(&self, raw: &str) -> Result<String, String> {
        let drop = |mut c: Value| {
            let keep: Vec<String> = str_list(&c["permissions"]["allow"])
                .into_iter()
                .filter(|x| x != raw)
                .collect();
            c["permissions"] = json!({"allow": keep});
            c
        };
        let has = |v: &Value| {
            str_list(&v["permissions"]["allow"])
                .iter()
                .any(|x| x == raw)
        };
        let project = self.effective().2;
        if let Some(p) = &project {
            let lr = p["localRoot"].as_str().unwrap_or("");
            if has(
                &crate::project_config::read_layer(&crate::project_config::local_file(lr))["cfg"],
            ) {
                return crate::project_config::update_local_config(lr, drop);
            }
        }
        let g = crate::config::load_config();
        if has(&g) {
            let next = drop(g);
            crate::config::update_config(|m| {
                if let Value::Object(n) = next {
                    *m = n
                }
            })
            .map_err(|e| e.to_string())?;
            return Ok(crate::paths::tango_dir()
                .join("config.json")
                .to_string_lossy()
                .into_owned());
        }
        if let Some(p) = &project {
            let pf = crate::project_config::project_file(p["root"].as_str().unwrap_or(""));
            if has(&crate::project_config::read_layer(&pf)["cfg"]) {
                return Err(format!(
                    "该规则来自项目共享配置 {pf}，请直接编辑该文件（它随仓库提交）"
                ));
            }
        }
        Err(format!("rule not found: {raw}"))
    }
}

fn expand_home(dir: &str) -> String {
    let h = crate::paths::home_dir();
    if dir == "~" {
        return h.to_string_lossy().into_owned();
    }
    match dir.strip_prefix("~/") {
        Some(r) => h.join(r).to_string_lossy().into_owned(),
        None => dir.to_string(),
    }
}

fn git_branch(cwd: &str) -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(cwd)
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

impl Serve {
    pub(super) fn dir_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "pwd" => self.ok(cmd, json!({"cwd": self.cwd()})),
            "cwds" => self.ok(cmd, json!({"dirs": super::cwd_choices()})),
            "cd" => {
                let dir = expand_home(crate::jsstr::trim(&arg(cmd, "dir")));
                let target = crate::jsstr::js_resolve(&self.cwd(), &dir)
                    .to_string_lossy()
                    .into_owned();
                if !std::path::Path::new(&target).is_dir() {
                    self.fail(cmd, format!("cd: not a directory: {target}"));
                    return true;
                }
                crate::misc::remember_cwd(&target);
                let old = std::mem::replace(&mut self.live.lock().unwrap().cwd, target.clone());
                if old != target {
                    self.emit_detached("cwd_changed", json!({"oldCwd": old, "newCwd": target}));
                }
                self.refresh_live_rules();
                self.ask_trust();
                let _ = self.st().write_meta(json!({"cwd": target}));
                self.ok(cmd, json!({"cwd": target, "branch": git_branch(&target)}));
            }
            "add_dir" => {
                let dir = crate::jsstr::trim(&arg(cmd, "dir")).to_string();
                let target = crate::jsstr::js_resolve(&self.cwd(), &dir)
                    .to_string_lossy()
                    .into_owned();
                if !std::path::Path::new(&target).is_dir() {
                    self.fail(cmd, format!("add_dir: not a directory: {target}"));
                    return true;
                }
                let t = target.clone();
                match self.edit_nearest(move |mut c| {
                    c["extraDirs"] = json!(add_unique(&c["extraDirs"], &[t]));
                    c
                }) {
                    Ok((path, c)) => self.ok(
                        cmd,
                        json!({"extraDirs": str_list(&c["extraDirs"]), "path": path}),
                    ),
                    Err(e) => self.fail(cmd, e),
                }
            }
            _ => return false,
        }
        true
    }
}

impl Serve {
    pub(super) fn misc_settings(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "set_language" => {
                let Some(l) = parse_language(&arg(cmd, "language")) else {
                    self.fail(
                        cmd,
                        format!(
                            "bad language \"{}\" (zh|en|auto)",
                            js_field(cmd, "language")
                        ),
                    );
                    return true;
                };
                self.save_key("language", Some(json!(l)));
                *self.lang_setting.lock().unwrap() = l.to_string();
                self.ok(cmd, json!({"language": l}));
            }
            "set_statusline" => {
                let t = if cmd.get("template") == Some(&Value::Null) {
                    None
                } else {
                    Some(arg(cmd, "template"))
                };
                if let Some(t) = &t {
                    if !t.contains('{') {
                        self.fail(cmd, "statusline: template has no {placeholder}");
                        return true;
                    }
                }
                self.save_key("statusline", t.clone().map(Value::String));
                self.ok(cmd, json!({"template": t}));
            }
            "set_autocompact" => {
                let raw = &cmd["value"];
                let bad = "autocompact: use a fraction (0.5), percent (50 / 50%) or \"off\"";
                let v = match raw {
                    Value::String(s) if s == "off" => Some(0.0),
                    Value::Number(n) => {
                        let n = n.as_f64().unwrap_or(f64::NAN);
                        if n == 0.0 {
                            Some(0.0)
                        } else if n > 0.0 && n < 1.0 {
                            Some(n)
                        } else if n.fract() == 0.0 && (1.0..=100.0).contains(&n) {
                            Some(n / 100.0)
                        } else {
                            None
                        }
                    }
                    Value::String(s) if is_pct(s) => {
                        let n: f64 = s.trim_end_matches('%').parse().unwrap_or(0.0);
                        Some(if s.ends_with('%') || n >= 1.0 {
                            n / 100.0
                        } else {
                            n
                        })
                    }
                    _ => None,
                };
                let Some(v) = v else {
                    self.fail(cmd, bad);
                    return true;
                };
                self.live.lock().unwrap().compact_at = v;
                self.save_key(
                    "autocompact",
                    Some(if v == 0.0 { json!("off") } else { jsnum(v) }),
                );
                self.ok(cmd, json!({"autocompact": jsnum(v)}));
            }
            "cache" => {
                // P0-5: the hit-rate curve over recent requests, the totals, and the verdict that
                // says whose fault a collapse is (ours: the prefix changed; the channel's: a
                // stable prefix reading zero).
                let dir = crate::serve::sessions_dir();
                let samples = crate::cache_health::recent_samples(&dir, 3);
                let zh = crate::serve::interface_language(
                    self.config.lock().unwrap()["language"].as_str().unwrap_or("auto"),
                ) == "zh";
                let report = crate::cache_health::report(&samples, zh);
                self.ok(cmd, json!({"report": report, "samples": samples.len()}));
            }
            "budget" => {
                // /budget            — show the lines and what this session has spent
                // /budget 30         — the pause line becomes ¥30 (warn line = half)
                // /budget 0          — the gate off for this session
                // /budget hard on|off — whether a headless run stops at the pause line
                let raw = arg(cmd, "value");
                let raw = crate::jsstr::trim(&raw).to_string();
                if raw.is_empty() {
                    let (b, spent_usd) = {
                        let lv = self.live.lock().unwrap();
                        (lv.budget.clone(), lv.total_cost_usd)
                    };
                    let rate = crate::cost::cny_rate();
                    self.ok(cmd, json!({
                        "warnCny": jsnum(b.warn_cny), "pauseCny": jsnum(b.pause_cny),
                        "perCallCny": jsnum(b.per_call_cny), "hard": b.hard,
                        "spentCny": jsnum(crate::cost::usd_to_cny(spent_usd, rate)),
                        "totalCostUsd": jsnum(spent_usd), "cnyRate": jsnum(rate),
                    }));
                    return true;
                }
                let lower = raw.to_lowercase();
                if lower.starts_with("hard") {
                    let on = lower.contains("on") || lower.contains("true") || lower.contains("yes");
                    let off = lower.contains("off") || lower.contains("false") || lower.contains("no");
                    if !on && !off {
                        self.fail(cmd, "/budget hard on|off");
                        return true;
                    }
                    let hard = on && !off;
                    self.live.lock().unwrap().budget.hard = hard;
                    self.save_key("budgetHard", Some(json!(hard)));
                    self.ok(cmd, json!({"hard": hard}));
                    return true;
                }
                let n: f64 = match crate::jsstr::trim(&raw).parse() {
                    Ok(v) => v,
                    Err(_) => {
                        self.fail(cmd, "/budget [<CNY>|hard on|off] — a number is the pause line, 0 turns the gate off");
                        return true;
                    }
                };
                {
                    let mut lv = self.live.lock().unwrap();
                    lv.budget.pause_cny = n;
                    lv.budget.warn_cny = n / 2.0;
                    // a new line means a fresh chance to warn and to pause
                    lv.budget_warned = false;
                    lv.budget_ignored = false;
                }
                self.save_key(
                    "budget",
                    Some(json!({"warnCny": n / 2.0, "pauseCny": n})),
                );
                self.ok(cmd, json!({"warnCny": jsnum(n / 2.0), "pauseCny": jsnum(n)}));
            }
            "queue" => {
                let f = self.flow.lock().unwrap();
                let now = now_ms();
                self.ok(cmd, json!({"running": f.running_text, "queued": f.queued.iter().map(|(t, at)| json!({"text": t, "waitedMs": now.saturating_sub(*at)})).collect::<Vec<_>>()}));
            }
            "goal" => self.goal_cmd(cmd),
            _ => return false,
        }
        true
    }
}

/// /^\d+(\.\d+)?%?$/
fn is_pct(s: &str) -> bool {
    let body = s.strip_suffix('%').unwrap_or(s);
    let (a, b) = match body.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    !a.is_empty()
        && a.bytes().all(|c| c.is_ascii_digit())
        && b.map(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
            .unwrap_or(true)
}

impl Serve {
    /// The agent's model switch from the immediate lane: live state + the session's model entry.
    pub(super) fn switch_model(&self, m: &Value) {
        self.live.lock().unwrap().model = m.clone();
        let _ = self.st().set_model(m["id"].as_str().unwrap_or(""));
    }

    pub(super) fn model_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "set_plan" => {
                let was = self.perm.lock().unwrap().plan;
                let on = cmd["on"] == json!(true);
                self.perm.lock().unwrap().plan = on;
                let mut note: Option<String> = None;
                let cur = self.model()["id"].as_str().unwrap_or("").to_string();
                if on && !was {
                    let plan_value = self.effective().0["roles"]["plan"].clone();
                    if !plan_value.is_null() {
                        let models = crate::config::load_models();
                        let groups = self.effective().0["groups"].clone();
                        match crate::config::model_chain(&plan_value, &models, &groups) {
                            Ok(chain)
                                if !(chain.len() == 1 && chain[0]["id"].as_str() == Some(cur.as_str())) =>
                            {
                                let prev_chain = self.live.lock().unwrap().chain.clone();
                                let plan_ids: Vec<String> = chain
                                    .iter()
                                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                                    .collect();
                                let prev_group = self.live.lock().unwrap().group.clone();
                                *self.model_before_plan.lock().unwrap() = Some(PlanHold {
                                    prev_id: cur.clone(),
                                    prev_chain,
                                    prev_group,
                                    plan_ids,
                                });
                                {
                                    let mut live = self.live.lock().unwrap();
                                    live.model = chain[0].clone();
                                    live.chain = chain;
                                    live.group = plan_value.as_str().and_then(|s| {
                                        crate::config::session_group(
                                            &json!({"groups": groups, "model": s}),
                                            Some(s),
                                        )
                                    });
                                }
                                let _ = self.st().set_model(self.model()["id"].as_str().unwrap_or(""));
                            }
                            Ok(_) => {}
                            Err(e) => note = Some(format!("roles.plan: {e}")),
                        }
                    }
                } else if !on && was {
                    if let Some(hold) = self.model_before_plan.lock().unwrap().take() {
                        if hold.plan_ids.iter().any(|id| id == &cur) {
                            if let Some(f) = crate::config::load_models()
                                .into_iter()
                                .find(|m| m["id"] == hold.prev_id.as_str())
                            {
                                {
                                    let mut live = self.live.lock().unwrap();
                                    live.model = f;
                                    live.chain = hold.prev_chain;
                                    live.group = hold.prev_group;
                                }
                                let _ = self.st().set_model(&hold.prev_id);
                            }
                        }
                    }
                }
                let mut d = json!({"plan": on, "model": self.model()["id"], "contextWindow": self.window()});
                {
                    let live = self.live.lock().unwrap();
                    let home = live
                        .chain
                        .first()
                        .and_then(|m| m["id"].as_str())
                        .unwrap_or("");
                    d["modelHome"] = json!(home);
                    d["modelGroup"] = match &live.group {
                        Some(g) => json!(g),
                        None => Value::Null,
                    };
                }
                if let Some(n) = note {
                    d["warning"] = json!(n);
                }
                self.ok(cmd, d);
            }
            "set_model" => self.set_model(cmd),
            _ => return false,
        }
        true
    }

    fn set_model(&self, cmd: &Value) {
        let q = crate::jsstr::trim(&arg(cmd, "modelId")).to_string();
        let models = crate::config::load_models();
        let groups = self.effective().0["groups"].clone();
        // A name with no slash that names a group keeps the whole list. An id, or a fuzzy
        // query, pins that one model.
        let grouped = if !q.is_empty() && !q.contains('/') {
            crate::config::model_chain(&json!(q), &models, &groups).ok()
        } else {
            None
        };
        let is_group = grouped.is_some();
        // A suggested group the config does not define is not a fuzzy model query: say how
        // to set it up, and keep the current model.
        if grouped.is_none() && !q.contains('/') && crate::config::SUGGESTED_GROUPS.contains(&q.as_str()) {
            let zh = self.ui("zh", "en") == "zh";
            let ids: Vec<String> = models
                .iter()
                .filter(|m| crate::config::has_key(m))
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect();
            // the long text rides on the failed reply, not into the transcript: the TUI opens
            // it under the input box, the desktop window puts it in its chat
            return self.reply(
                cmd,
                false,
                Some(json!({"help": crate::config::group_help(&q, &ids, zh)})),
                Some(crate::config::group_missing_short(&q, zh)),
            );
        }
        let (model, chain, saved_name) = if let Some(chain) = grouped {
            let model = chain[0].clone();
            (model, chain, q.clone())
        } else {
            let model = match crate::config::pick_model(&models, &json!({}), Some(&q)) {
                Ok(m) => m,
                Err(e) => return self.fail(cmd, e),
            };
            let id = model["id"].as_str().unwrap_or("").to_string();
            let chain = vec![model.clone()];
            (model, chain, id)
        };
        let id = model["id"].as_str().unwrap_or("").to_string();
        let efforts = crate::reasoning::efforts_for(&model);
        let wanted = if cmd.get("effort").is_none() {
            None
        } else {
            Some(crate::jsstr::trim(&js_field(cmd, "effort")).to_lowercase())
        };
        if let Some(w) = &wanted {
            if w != "off" && !efforts.contains(w) {
                let takes = if efforts.is_empty() {
                    "none".to_string()
                } else {
                    efforts.join(" | ")
                };
                return self.fail(cmd, format!("effort \"{w}\": {id} takes {takes} | off"));
            }
        }
        let cfg = crate::config::load_config();
        let remembered = cfg["efforts"][&id].as_str().map(String::from);
        let use_effort = match &wanted {
            Some(w) => (w != "off").then(|| w.clone()),
            None => remembered.filter(|r| efforts.contains(r)),
        };
        let prev = self.live.lock().unwrap().effort.clone();
        let dropped = if wanted.is_none() && use_effort.is_none() {
            prev.filter(|p| !efforts.contains(p))
        } else {
            None
        };
        self.live.lock().unwrap().effort = use_effort.clone();
        self.switch_model(&model);
        let skipped = {
            let mut live = self.live.lock().unwrap();
            live.chain = chain;
            live.group = is_group.then(|| q.clone());
            live.skipped.clone()
        };
        skipped.lock().unwrap().clear();
        let save = cmd["save"] != json!(false);
        if save {
            let mut map = cfg["efforts"].as_object().cloned().unwrap_or_default();
            if let Some(w) = &wanted {
                if w == "off" {
                    map.shift_remove(&id);
                } else {
                    map.insert(id.clone(), json!(w));
                }
            }
            let saved_name = saved_name.clone();
            let _ = crate::config::update_config(move |m| {
                m.insert("model".into(), json!(saved_name));
                m.insert("efforts".into(), Value::Object(map));
            });
        }
        let mut d = json!({"model": id, "modelHome": id.clone()});
        d["modelGroup"] = if is_group { json!(q) } else { Value::Null };
        if let Some(w) = crate::config::key_problem(&model) {
            d["warning"] = json!(w);
        }
        d["contextWindow"] = model
            .get("contextWindow")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!(128000));
        d["effort"] = json!(use_effort.unwrap_or_else(|| "off".into()));
        d["efforts"] = json!(efforts);
        d["saved"] = json!(save);
        if let Some(x) = dropped {
            d["effortDropped"] = json!(x);
        }
        self.ok(cmd, d);
    }
}

#[cfg(test)]
mod global_scope_tests {
    use super::*;
    use crate::permissions::{decide, parse_rule, AllowRule, Decision};

    #[test]
    fn allow_edits_keep_the_other_keys_and_merge_across_layers() {
        let global = with_allow_added(
            &json!({"model": "m", "permissions": {"allow": ["tool:diff"]}}),
            &["bash:git push".into(), "tool:diff".into()],
        );
        assert_eq!(global["model"], "m");
        assert_eq!(
            global["permissions"]["allow"],
            json!(["tool:diff", "bash:git push"])
        );
        let dropped = with_allow_dropped(&global, "tool:diff");
        assert_eq!(dropped["permissions"]["allow"], json!(["bash:git push"]));

        // a global rule and a project rule add up: the gate sees both, in any directory
        let project = json!({"permissions": {"allow": ["bash:cargo test"]}});
        let merged = crate::project_config::merge_layer(&dropped, &project, Some("/w"));
        let rules: Vec<AllowRule> = merged["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| parse_rule(v.as_str().unwrap_or("")).ok())
            .collect();
        let call = json!({"name": "bash", "input": {"command": "git push origin main"}});
        assert_eq!(
            decide("ask", &call, "/other/project", &rules, &[]),
            Decision::Allow
        );
    }
}
