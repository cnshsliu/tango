//! serve.ts queued model work besides prompts: /btw, /recap, /review, /security-review, plus
//! /import, /doctor and /skill save.
use super::cmds::arg;
use super::*;

fn texts(m: &Value) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect()
        })
        .unwrap_or_default()
}

const NO_DIFF: &str = "(no diff for those paths)";

impl Serve {
    pub(super) fn ask_cmds(&self, agent: &mut A, cmd: &Value, name: &str) -> bool {
        match name {
            "btw" | "recap" | "solo" | "solo_sys" => {
                let text = if name == "recap" {
                    "用一两句话总结当前对话到目前为止的要点，直接给出总结，不要任何前缀。"
                        .to_string()
                } else {
                    arg(cmd, "text")
                };
                if crate::jsstr::trim(&text).is_empty() {
                    self.fail(cmd, format!("{name}: empty text"));
                    return true;
                }
                self.flow.lock().unwrap().running_text = Some(if name == "recap" {
                    "/recap".into()
                } else if name == "solo" {
                    "/solo".into()
                } else if name == "solo_sys" {
                    "/solo-sys".into()
                } else {
                    text.clone()
                });
                let (out, id) = (self.out.clone(), cmd["id"].clone());
                let mut on_event = |ev: &Value| {
                    if ev["type"] != "done" {
                        out.send(json!({"type": "btw_stream", "id": id, "event": ev}));
                    }
                };
                let r = match name {
                    "solo" => agent.ask_solo(&text, &mut on_event),
                    "solo_sys" => agent.ask_solo_sys(&text, &mut on_event),
                    _ => agent.ask(&text, &mut on_event),
                };
                match r {
                    Ok(m) if name == "recap" => self.ok(cmd, json!({"text": texts(&m)})),
                    Ok(m) => self.ok(cmd, json!({"text": texts(&m), "stopReason": m["stopReason"].as_str().unwrap_or("stop")})),
                    Err(e) => self.fail(cmd, e.message()),
                }
                let mut f = self.flow.lock().unwrap();
                if !f.in_flight {
                    f.running_text = None;
                }
            }
            "review" | "security_review" => self.review(agent, cmd, name),
            "flow_review" => self.flow_review_cmd(agent, cmd),
            _ => return false,
        }
        true
    }

    fn flow_review_cmd(&self, agent: &mut A, cmd: &Value) {
        let cwd = self.cwd();
        if !std::path::Path::new(&cwd).exists() {
            return self.fail(cmd, crate::agent::cwd_missing_message(&cwd));
        }
        let out = self.out.clone();
        match agent.flow_review_now(&mut |ev: &Value| {
            if ev["type"] != "done" {
                out.send(json!({"type": "stream", "event": ev}));
            }
        }) {
            Ok(crate::agent::FlowReviewEnd::Fixed(m)) => self.ok(
                cmd,
                json!({"done": true, "flowReview": "fixed", "stopReason": m["stopReason"].as_str().unwrap_or("stop")}),
            ),
            Ok(crate::agent::FlowReviewEnd::Clean) => {
                self.notice(self.ui("复查没有实质问题", "Review found nothing substantive"));
                self.ok(cmd, json!({"done": true, "flowReview": "clean"}));
            }
            Ok(crate::agent::FlowReviewEnd::NoDiff) => {
                self.notice(self.ui(
                    "工作区干净 — 没有可审查的改动",
                    "Working tree clean — nothing to review",
                ));
                self.ok(cmd, json!({"done": true, "flowReview": "empty"}));
            }
            Ok(crate::agent::FlowReviewEnd::NoReviewer) => {
                self.notice(self.ui(
                    "没有 reviewer 子代理，无法复查",
                    "No reviewer sub-agent, so nothing was reviewed",
                ));
                self.ok(cmd, json!({"done": true, "flowReview": "none"}));
            }
            Ok(crate::agent::FlowReviewEnd::Stopped) => self.ok(
                cmd,
                json!({"done": true, "flowReview": "stopped", "stopReason": "aborted"}),
            ),
            Err(e) => self.fail(cmd, e.message()),
        }
    }

    fn review(&self, agent: &mut A, cmd: &Value, name: &str) {
        let cwd = self.cwd();
        let paths: Vec<String> = cmd["paths"]
            .as_array()
            .map(|a| a.iter().map(super::cmds::js_str).collect())
            .unwrap_or_else(|| vec![".".into()]);
        let un = result_text(&crate::tools::diff_tool(&cwd, &paths, false)["content"]);
        let st = result_text(&crate::tools::diff_tool(&cwd, &paths, true)["content"]);
        let diff = if un == NO_DIFF && st == NO_DIFF {
            un.clone()
        } else {
            [
                if st == NO_DIFF { "" } else { &st },
                if un == NO_DIFF { "" } else { &un },
            ]
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
        };
        if diff == NO_DIFF {
            return self.ok(
                cmd,
                json!({"text": "工作区干净 — 没有可审查的改动", "done": true, "reviewed": false}),
            );
        }
        let ins = if name == "review" {
            "你是资深代码评审。审查以下工作区 diff：找出正确性问题（逻辑错误、边界、错误处理）、可读性问题与测试缺口。按 严重度 排序列出发现，每条给出文件:行 与修复建议；没有实质问题就明说。用中文。"
        } else {
            "你是安全评审专家。审查以下工作区 diff：找出注入、路径穿越、命令注入、密钥泄露、越权与不安全的依赖变更。按 严重度 排序列出，每条给出文件:行 与修复建议；没有风险就明说。用中文。"
        };
        let text = format!(
            "{ins}\n\n<diff>\n{}\n</diff>",
            crate::jsstr::take16(&diff, 60_000)
        );
        if !std::path::Path::new(&cwd).exists() {
            return self.fail(cmd, crate::agent::cwd_missing_message(&cwd));
        }
        let out = self.out.clone();
        match agent.prompt(&text, vec![], None, &mut |ev: &Value| {
            if ev["type"] != "done" {
                out.send(json!({"type": "stream", "event": ev}));
            }
        }) {
            Ok(m) => self.ok(cmd, json!({"done": true, "reviewed": true, "stopReason": m["stopReason"].as_str().unwrap_or("stop")})),
            Err(e) => self.fail(cmd, e.message()),
        }
    }
}

/// tool.replace(/(?<=[a-z0-9])([A-Z])/g, '_$1').toLowerCase()
fn snake(tool: &str) -> String {
    let mut out = String::new();
    let mut prev: Option<char> = None;
    for c in tool.chars() {
        if c.is_ascii_uppercase()
            && prev
                .map(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                .unwrap_or(false)
        {
            out.push('_');
        }
        out.push(c);
        prev = Some(c);
    }
    out.to_lowercase()
}

/// /^(\w+)\((.*)\)$/ (`.` stops at line breaks)
fn tool_args(raw: &str) -> Option<(String, String)> {
    let open = raw.find('(')?;
    let tool = &raw[..open];
    if tool.is_empty()
        || !tool.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || !raw.ends_with(')')
    {
        return None;
    }
    let inner = &raw[open + 1..raw.len() - 1];
    if inner.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((tool.to_string(), inner.to_string()))
}

impl Serve {
    pub(super) fn import(&self, cmd: &Value) {
        let cwd = self.cwd();
        let source = arg(cmd, "source");
        let home = crate::paths::home_dir();
        let read = |p: std::path::PathBuf| {
            std::fs::read_to_string(&p)
                .map_err(|e| crate::tools::node_err(&e, "open", &p.to_string_lossy()))
        };
        let raw_json = match source.as_str() {
            "claude-code" => read(
                std::path::Path::new(&cwd)
                    .join(".claude")
                    .join("settings.json"),
            ),
            "grok" => read(home.join(".grok").join("settings.json")),
            "codex" => return self.import_codex(cmd, &cwd),
            _ => {
                return self.fail(
                    cmd,
                    format!("import: unknown source \"{source}\" (claude-code | grok | codex)"),
                )
            }
        };
        let parsed =
            raw_json.and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()));
        let parsed = match parsed {
            Ok(v) => v,
            Err(e) => return self.fail(cmd, format!("import {source}: {e}")),
        };
        let entries: Vec<String> = parsed["permissions"]["allow"]
            .as_array()
            .map(|a| a.iter().map(super::cmds::js_str).collect())
            .unwrap_or_default();
        let names: Vec<String> = crate::toolbox::builtin_schemas()
            .iter()
            .filter_map(|s| s["name"].as_str().map(String::from))
            .collect();
        let (mut imported, mut skipped) = (Vec::<String>::new(), Vec::<Value>::new());
        for raw in entries {
            let m = tool_args(&raw);
            let (tool, a) = m.clone().unwrap_or((raw.clone(), String::new()));
            if m.is_some() && (tool == "Bash" || tool == "bash") {
                let a2 = a
                    .strip_suffix(":*")
                    .or_else(|| a.strip_suffix('*'))
                    .unwrap_or(&a);
                let pre = crate::jsstr::trim(a2.split(':').next().unwrap_or("")).to_string();
                if pre.is_empty() {
                    skipped.push(json!({"raw": raw, "reason": "no command prefix"}))
                } else {
                    imported.push(format!("bash:{pre}"))
                }
            } else if m.is_some() && ["Write", "Edit", "write", "edit"].contains(&tool.as_str()) {
                let r0 = a.trim_end_matches('*');
                let r0 = r0.split("**").next().unwrap_or("").trim_end_matches('/');
                let p = match r0.strip_prefix("~/") {
                    Some(r) => home.join(r).to_string_lossy().into_owned(),
                    None => r0.to_string(),
                };
                if !p.is_empty() && !p.contains('*') {
                    imported.push(format!("path:{p}"))
                } else {
                    skipped.push(json!({"raw": raw, "reason": "wildcard path not representable"}))
                }
            } else if m.is_none() || a.is_empty() {
                let s = snake(&tool);
                if names.contains(&s) {
                    imported.push(format!("tool:{s}"))
                } else {
                    skipped.push(json!({"raw": raw, "reason": format!("no matching tool \"{s}\"")}))
                }
            } else {
                skipped.push(json!({"raw": raw, "reason": "unsupported shape"}));
            }
        }
        match self.add_rules_pub(&imported) {
            Ok(path) => self.ok(
                cmd,
                json!({"imported": imported, "skipped": skipped, "path": path}),
            ),
            Err(e) => self.fail(cmd, e),
        }
    }

    fn import_codex(&self, cmd: &Value, cwd: &str) {
        let p = if cmd["path"].is_null() || cmd["path"] == "" {
            crate::paths::home_dir().join(".codex").join("config.toml")
        } else {
            crate::jsstr::js_resolve(cwd, &super::cmds::js_str(&cmd["path"]))
        };
        let ps = p.to_string_lossy().into_owned();
        let toml = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) => {
                return self.fail(
                    cmd,
                    format!("import codex: {}", crate::tools::node_err(&e, "open", &ps)),
                )
            }
        };
        let mut cmds: Vec<String> = Vec::new();
        let mut trusted = false;
        for line in toml.split('\n') {
            let l = line.trim_start();
            if l.starts_with('[') {
                let inner = l.trim_start_matches('[');
                if let Some(end) = inner.find(']').filter(|e| *e > 0) {
                    trusted = inner[..end].to_lowercase().contains("trusted");
                    continue;
                }
            }
            if !trusted {
                continue;
            }
            if let Some(rest) = l.strip_prefix("command") {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    if let Some(q) = rest.trim_start().strip_prefix('"') {
                        if let Some(end) = q.find('"').filter(|e| *e > 0) {
                            cmds.push(q[..end].to_string());
                        }
                    }
                }
            }
        }
        let (mut imported, mut skipped) = (Vec::<String>::new(), Vec::<Value>::new());
        for c in &cmds {
            match crate::permissions::parse_rule(&format!("bash:{c}")) {
                Ok(_) => imported.push(format!("bash:{c}")),
                Err(e) => skipped.push(json!({"raw": format!("command = \"{c}\""), "reason": e})),
            }
        }
        if cmds.is_empty() {
            skipped.push(json!({"raw": ps, "reason": "no trusted command entries found"}));
        }
        match self.add_rules_pub(&imported) {
            Ok(path) => self.ok(
                cmd,
                json!({"imported": imported, "skipped": skipped, "path": path}),
            ),
            Err(e) => self.fail(cmd, e),
        }
    }
}

impl Serve {
    pub(super) fn misc_queued(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "import" => self.import(cmd),
            "doctor" => {
                let cfg = self.config.lock().unwrap().clone();
                let checks: Vec<Value> =
                    crate::doctor::run_doctor(&self.cwd(), &self.model(), &cfg)
                        .iter()
                        .map(|c| c.to_json())
                        .collect();
                self.ok(cmd, json!({"checks": checks}));
            }
            "save_skill" => self.save_skill(cmd),
            _ => return false,
        }
        true
    }

    fn save_skill(&self, cmd: &Value) {
        let a = crate::jsstr::trim(&arg(cmd, "arg")).to_string();
        let cwd = self.cwd();
        let fin = ["finish", "定稿"].iter().find_map(|k| {
            a.strip_prefix(k)
                .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
        });
        if let Some(rest) = fin {
            let file = rest.trim_start();
            if file.is_empty() {
                return self.ok(cmd, json!({"drafts": crate::skills::list_drafts()}));
            }
            let root = std::path::Path::new(&cwd).join(".tango").join("skills");
            return match crate::skills::promote_draft(file, &root.to_string_lossy()) {
                Ok((_, f)) => self.ok(cmd, json!({"skill": f})),
                Err(e) => self.fail(cmd, e),
            };
        }
        let all = self.st().all_messages();
        let first = all.iter().find(|m| m["role"] == "user").and_then(|m| {
            m["content"]
                .as_array()?
                .iter()
                .find(|b| b["type"] == "text")
                .and_then(|b| b["text"].as_str().map(String::from))
        });
        let title = if !a.is_empty() {
            a.clone()
        } else {
            first
                .map(|t| crate::jsstr::take16(&t, 60))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "workflow".into())
        };
        let msgs: Vec<crate::types::Message> = all
            .iter()
            .filter_map(|m| serde_json::from_value(m.clone()).ok())
            .collect();
        match crate::skills::save_draft(&title, (!a.is_empty()).then_some(a.as_str()), &msgs, &cwd)
        {
            Ok((f, _)) => self.ok(cmd, json!({"draft": f})),
            Err(e) => self.fail(cmd, e),
        }
    }
}
