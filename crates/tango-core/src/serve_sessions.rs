//! serve.ts session reads: preview, resolve, rename, find, export, transcript, tree, handoff queue.
use super::cmds::arg;
use super::*;

fn text_of(m: &Value, sep: &str) -> String {
    m["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|b| b["type"] == "text")
                .map(|b| b["text"].as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join(sep)
        })
        .unwrap_or_default()
}

/// JSON.stringify(x ?? {})
fn input_json(v: &Value) -> String {
    if v.is_null() {
        "{}".into()
    } else {
        v.to_string()
    }
}

fn result_body(b: &Value, sep: &str) -> String {
    b["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| {
                    if c["type"] == "text" {
                        c["text"].as_str().unwrap_or("")
                    } else {
                        "[image]"
                    }
                })
                .collect::<Vec<_>>()
                .join(sep)
        })
        .unwrap_or_default()
}

/// text.split('\n')[0].slice(0, n)
fn first_line(t: &str, n: usize) -> String {
    crate::jsstr::take16(t.split('\n').next().unwrap_or(""), n)
}

/// lowercase the JS way for search (ASCII + Unicode simple lowercase)
fn js_lower(s: &str) -> String {
    s.to_lowercase()
}

impl Serve {
    pub(super) fn session_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "session_preview" => {
                let r = resolve_session_id(&arg(cmd, "session")).and_then(|id| {
                    SessionStore::open(&sessions_dir(), &id).map_err(|e| e.to_string())
                });
                match r {
                    Ok(other) => {
                        let mut lines: Vec<String> = Vec::new();
                        for m in other.all_visible_messages() {
                            let raw = text_of(&m, " ");
                            let t = if m["role"] == "assistant" {
                                // old blocks may still carry inline think tags: preview the answer
                                let (thinking, answer) = crate::thinktag::split_text(&raw);
                                if crate::jsstr::trim(&answer).is_empty() {
                                    thinking
                                } else {
                                    answer
                                }
                            } else {
                                raw
                            };
                            if crate::jsstr::trim(&t).is_empty() {
                                continue;
                            }
                            let snip = crate::jsstr::take16(
                                &crate::jsstr::collapse_ws(crate::jsstr::trim(&t)),
                                200,
                            );
                            lines.push(if m["role"] == "user" {
                                format!("❯ {snip}")
                            } else {
                                format!("• {snip}")
                            });
                            if lines.len() >= 20 {
                                break;
                            }
                        }
                        let p = if lines.is_empty() {
                            "（无消息）".to_string()
                        } else {
                            lines.join("\n")
                        };
                        self.ok(cmd, json!({"preview": p}));
                    }
                    Err(e) => self.reply(cmd, false, Some(json!({"error": e})), None),
                }
            }
            "session_resolve" => match resolve_session_id(crate::jsstr::trim(&arg(cmd, "session")))
            {
                Ok(id) => self.ok(cmd, json!({"id": id})),
                Err(e) => self.fail(cmd, e),
            },
            "session_rename" => {
                let name = crate::jsstr::trim(&arg(cmd, "name")).to_string();
                let r = resolve_session_id(&arg(cmd, "session")).and_then(|id| {
                    if id == self.st().id {
                        self.st().rename(&name).map_err(|e| e.to_string())
                    } else {
                        SessionStore::open(&sessions_dir(), &id)
                            .and_then(|mut s| s.rename(&name))
                            .map_err(|e| e.to_string())
                    }
                });
                match r {
                    Ok(()) => self.ok(cmd, json!({})),
                    Err(e) => self.reply(cmd, false, Some(json!({"error": e})), None),
                }
            }
            "session_alias" => {
                let alias = crate::jsstr::trim(&arg(cmd, "alias")).to_string();
                let target = if cmd["session"].is_null() {
                    Ok(self.st().id.clone())
                } else {
                    resolve_session_id(&arg(cmd, "session"))
                };
                let r = target.and_then(|id| {
                    if alias.chars().count() > 32 || alias.chars().any(|c| c.is_whitespace()) {
                        return Err(format!(
                            "alias: at most 32 characters, no whitespace (got \"{alias}\")"
                        ));
                    }
                    // one alias names one session: a taken alias is refused, whoever holds it
                    if !alias.is_empty() {
                        let taken: Vec<String> = SessionStore::list(&sessions_dir(), true)
                            .iter()
                            .filter(|s| {
                                s["id"].as_str() != Some(id.as_str())
                                    && s["alias"]
                                        .as_str()
                                        .map(|a| a.eq_ignore_ascii_case(&alias))
                                        .unwrap_or(false)
                            })
                            .filter_map(|s| s["id"].as_str().map(crate::session::short_id))
                            .collect();
                        if let Some(t) = taken.first() {
                            return Err(format!("alias \"{alias}\" already names session {t}"));
                        }
                    }
                    let write = |st: &mut SessionStore| {
                        st.set_alias((!alias.is_empty()).then_some(alias.as_str()))
                    };
                    if id == self.st().id {
                        write(&mut self.st())
                    } else {
                        write(
                            &mut SessionStore::open(&sessions_dir(), &id)
                                .map_err(|e| e.to_string())?,
                        )
                    }
                    .map_err(|e| e.to_string())?;
                    Ok(id)
                });
                match r {
                    Ok(id) => {
                        let set = !alias.is_empty();
                        self.ok(cmd, json!({"session": id, "alias": if set { json!(alias) } else { Value::Null }, "cleared": !set}))
                    }
                    Err(e) => self.fail(cmd, e),
                }
            }
            "rename" => {
                let name = crate::jsstr::trim(&arg(cmd, "name")).to_string();
                if name.is_empty() {
                    self.fail(cmd, "rename: empty name");
                    return true;
                }
                let _ = self.st().write_meta(json!({"name": name}));
                self.ok(cmd, json!({"name": name}));
            }
            "find" => self.find(cmd),
            "export" => self.export(cmd),
            "transcript" => self.transcript(cmd),
            "tree" => {
                let nodes: Vec<Value> = SessionStore::list(&sessions_dir(), false)
                    .iter()
                    .filter_map(|s| SessionStore::open(&sessions_dir(), s["id"].as_str()?).ok())
                    .map(|st| {
                        let m = st.meta().unwrap_or(Value::Null);
                        let mut o = serde_json::Map::new();
                        for (k, src) in [
                            ("sessionId", "id"),
                            ("name", "name"),
                            ("createdAt", "createdAt"),
                            ("forkOf", "forkOf"),
                            ("cwd", "cwd"),
                        ] {
                            if let Some(v) = m.get(src).filter(|v| !v.is_null()) {
                                o.insert(k.into(), v.clone());
                            }
                        }
                        Value::Object(o)
                    })
                    .collect();
                self.ok(cmd, json!({"nodes": nodes}));
            }
            "handoff_list" => self.handoff_list(cmd),
            "handoff_cancel" => {
                let r = crate::jsstr::trim(&arg(cmd, "queueId")).to_string();
                if r.is_empty() {
                    self.fail(cmd, "share cancel: which one? (queue id from /share list)");
                    return true;
                }
                match crate::collab::cancel_handoff(&r) {
                    Ok(h) => self.ok(cmd, json!({"queueId": h["queueId"], "target": h["target"]})),
                    Err(e) => self.fail(cmd, e),
                }
            }
            _ => return false,
        }
        true
    }
}

impl Serve {
    fn handoff_list(&self, cmd: &Value) {
        let purged = crate::collab::purge_expired_handoffs(now_ms());
        if !purged.is_empty() {
            let items = |sep: &str| {
                purged
                    .iter()
                    .map(|h| {
                        format!(
                            "{} ⇢ {}",
                            h["queueId"].as_str().unwrap_or(""),
                            short_id(h["target"].as_str().unwrap_or(""))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(sep)
            };
            let n = purged.len();
            self.notice(self.ui(
                &format!(
                    "⌛ 已删除 {n} 条过期摘要/记录（超过 7 天未并入）：{}",
                    items("，")
                ),
                &format!(
                    "⌛ Removed {n} expired brief(s)/transcript(s) (unmerged for over 7 days): {}",
                    items(", ")
                ),
            ));
        }
        let hs: Vec<Value> = crate::collab::list_handoffs(now_ms()).iter().map(|h| json!({
            "queueId": h["queueId"], "from": h["from"], "target": h["target"], "queuedAt": h["queuedAt"], "expired": h["expired"],
            "via": h.get("via").filter(|v| !v.is_null()).cloned().unwrap_or(json!("handoff")),
            "preview": crate::jsstr::take16(h["summary"].as_str().unwrap_or(""), 200),
        })).collect();
        self.ok(cmd, json!({"handoffs": hs}));
    }

    fn find(&self, cmd: &Value) {
        let needle = js_lower(&arg(cmd, "text"));
        if needle.is_empty() {
            return self.fail(cmd, "find: empty query");
        }
        let mut hits: Vec<Value> = Vec::new();
        for summ in SessionStore::list(&sessions_dir(), false) {
            if hits.len() >= 200 {
                break;
            }
            let Some(st) = summ["id"]
                .as_str()
                .and_then(|id| SessionStore::open(&sessions_dir(), id).ok())
            else {
                continue;
            };
            let vis = st.visible_indices();
            let mut per = 0;
            for (index, entry) in st.entries().iter().enumerate() {
                if per >= 20 {
                    break;
                }
                if entry["kind"] != "message" {
                    continue;
                }
                for b in entry["message"]["content"].as_array().unwrap_or(&vec![]) {
                    let text = match b["type"].as_str() {
                        Some("text") => b["text"].as_str().unwrap_or("").to_string(),
                        Some("tool_call") => input_json(&b["input"]),
                        _ => String::new(),
                    };
                    let Some(at) = js_index_of(&js_lower(&text), &needle) else {
                        continue;
                    };
                    let from = at.saturating_sub(40);
                    hits.push(json!({"sessionId": summ["id"], "entryIndex": index, "ts": entry["ts"], "firstLine": first_line(&text, 80), "snippet": crate::jsstr::slice16(&text, from, from + 120), "orphaned": !vis.contains(&index)}));
                    per += 1;
                    break;
                }
            }
        }
        self.ok(cmd, json!({"hits": hits}));
    }
}

/// indexOf in UTF-16 units.
fn js_index_of(hay: &str, needle: &str) -> Option<usize> {
    hay.find(needle).map(|b| crate::jsstr::len16(&hay[..b]))
}

impl Serve {
    fn export(&self, cmd: &Value) {
        let format = if cmd["format"] == "html" {
            "html"
        } else {
            "md"
        };
        let mut parts: Vec<String> = Vec::new();
        let mut in_orphan = false;
        let st = self.st();
        let vis = st.visible_indices();
        for (i, e) in st.entries().iter().enumerate() {
            if e["kind"] != "message" {
                continue;
            }
            let orph = !vis.contains(&i);
            if orph != in_orphan {
                parts.push(if orph {
                    "\n---\n**⟲ 以下为已回滚的未来（/redo 可找回）**\n".into()
                } else {
                    "\n---\n**⟲ 回到当前时间线**\n".into()
                });
                in_orphan = orph;
            }
            let role = e["message"]["role"].as_str().unwrap_or("");
            for b in e["message"]["content"].as_array().unwrap_or(&vec![]) {
                match b["type"].as_str() {
                    Some("text") => parts.push(format!(
                        "**{role}**: {}\n",
                        b["text"].as_str().unwrap_or("")
                    )),
                    Some("tool_call") => parts.push(format!(
                        "*tool {}* `{}`\n",
                        b["name"].as_str().unwrap_or(""),
                        crate::jsstr::take16(&input_json(&b["input"]), 200)
                    )),
                    Some("tool_result") => parts.push(format!(
                        "*result* {}\n",
                        crate::jsstr::take16(&result_body(b, "\n"), 500)
                    )),
                    _ => {}
                }
            }
        }
        let id = st.id.clone();
        drop(st);
        let body = parts.join("\n");
        let out = if format == "html" {
            format!("<!doctype html><meta charset=\"utf-8\"><title>tango export</title><style>body{{font-family:ui-monospace,monospace;max-width:60em;margin:2em auto;line-height:1.5;padding:0 1em}}hr{{border:0;border-top:1px dashed #999}}</style><pre>{}</pre>", body.replace('&', "&amp;").replace('<', "&lt;"))
        } else {
            format!("# tango 会话导出\n\n{body}")
        };
        let dir = crate::paths::tango_dir().join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("tango-export-{}.{format}", &id[..8.min(id.len())]));
        match std::fs::write(&path, out) {
            Ok(()) => self.ok(
                cmd,
                json!({"path": path.to_string_lossy(), "format": format}),
            ),
            Err(e) => self.fail(
                cmd,
                crate::tools::node_err(&e, "open", &path.to_string_lossy()),
            ),
        }
    }

    fn transcript(&self, cmd: &Value) {
        let mut lines: Vec<String> = Vec::new();
        let st = self.st();
        let vis = st.visible_indices();
        for (i, e) in st.entries().iter().enumerate() {
            if e["kind"] != "message" {
                continue;
            }
            let tag = if vis.contains(&i) { " " } else { "⟲" };
            let role = e["message"]["role"].as_str().unwrap_or("");
            for b in e["message"]["content"].as_array().unwrap_or(&vec![]) {
                match b["type"].as_str() {
                    Some("text") => {
                        let raw = b["text"].as_str().unwrap_or("");
                        // an old assistant block may keep inline think tags; show them apart
                        if role == "assistant" {
                            let (thinking, answer) = crate::thinktag::split_text(raw);
                            if !thinking.is_empty() {
                                lines.push(format!("{tag} {role} (thinking): {thinking}"));
                            }
                            if !answer.is_empty() {
                                lines.push(format!("{tag} {role}: {answer}"));
                            }
                        } else {
                            lines.push(format!("{tag} {role}: {raw}"));
                        }
                    }
                    Some("tool_call") => lines.push(format!(
                        "{tag} tool {}: {}",
                        b["name"].as_str().unwrap_or(""),
                        crate::jsstr::take16(&input_json(&b["input"]), 200)
                    )),
                    Some("tool_result") => lines.push(format!(
                        "{tag} result: {}",
                        crate::jsstr::take16(&result_body(b, " "), 400)
                    )),
                    _ => {}
                }
            }
        }
        drop(st);
        self.ok(cmd, json!({"text": lines.join("\n")}));
    }
}

/// Number.prototype.toFixed(4) for the money columns.
fn fixed4(x: f64) -> String {
    format!("{x:.4}")
}

fn esc(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Serve {
    pub(super) fn usage(&self, cmd: &Value) {
        let mut by_model: Vec<(String, u64, u64, u64, f64)> = Vec::new();
        let mut by_session: Vec<(String, String, f64, u64)> = Vec::new();
        let mut total = 0.0;
        let cur = self.model();
        for summ in SessionStore::list(&sessions_dir(), false)
            .into_iter()
            .take(500)
        {
            let Some(st) = summ["id"]
                .as_str()
                .and_then(|id| SessionStore::open(&sessions_dir(), id).ok())
            else {
                continue;
            };
            let mut sc = 0.0;
            for m in st.all_messages() {
                if m["role"] != "assistant" || !m["usage"].is_object() {
                    continue;
                }
                let spec = self
                    .priced
                    .iter()
                    .find(|p| p["id"] == m["model"])
                    .cloned()
                    .unwrap_or_else(|| cur.clone());
                let c = crate::cost::cost_usd(&spec, &m["usage"]);
                sc += c;
                total += c;
                let key = m["model"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| spec["id"].as_str().unwrap_or("").to_string());
                let pos = by_model.iter().position(|r| r.0 == key).unwrap_or_else(|| {
                    by_model.push((key.clone(), 0, 0, 0, 0.0));
                    by_model.len() - 1
                });
                let r = &mut by_model[pos];
                r.1 += 1;
                r.2 += m["usage"]["input"].as_u64().unwrap_or(0);
                r.3 += m["usage"]["output"].as_u64().unwrap_or(0);
                r.4 += c;
            }
            by_session.push((
                summ["id"].as_str().unwrap_or("").into(),
                summ["name"].as_str().unwrap_or("").into(),
                sc,
                summ["messages"].as_u64().unwrap_or(0),
            ));
        }
        by_model.sort_by(|a, b| b.4.partial_cmp(&a.4).unwrap_or(std::cmp::Ordering::Equal));
        by_session.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        let (ti, to) = by_model.iter().fold((0, 0), |a, r| (a.0 + r.2, a.1 + r.3));
        let data = json!({
            "totalCostUsd": jsnum(total), "totalTokens": {"input": ti, "output": to, "cacheRead": 0},
            "byModel": by_model.iter().map(|r| json!({"model": r.0, "requests": r.1, "input": r.2, "output": r.3, "costUsd": jsnum(r.4)})).collect::<Vec<_>>(),
            "bySession": by_session.iter().map(|r| json!({"id": r.0, "name": r.1, "costUsd": jsnum(r.2), "messages": r.3})).collect::<Vec<_>>(),
        });
        if cmd["cmd"] != "insights" {
            return self.ok(cmd, data);
        }
        let max_cost = by_session.iter().map(|x| x.2).fold(1.0_f64, f64::max);
        let rows = |title: &str, h: String| format!("<h2>{title}</h2><table>{h}</table>");
        let models: String = by_model.iter().map(|m| format!("<tr><td>{}</td><td class=num>{}</td><td class=num>{}</td><td class=num>{}</td><td class=num>${}</td></tr>", esc(&m.0), m.1, m.2, m.3, fixed4(m.4))).collect();
        let sessions: String = by_session.iter().map(|x| format!("<tr><td>{}</td><td>{}</td><td class=num>{}</td><td class=num>${}</td><td><div class=bar style=\"width:{}px\"></div></td></tr>", short_id(&x.0), x.1, x.3, fixed4(x.2), ((x.2 / max_cost) * 100.0).round())).collect();
        let html = format!("<!doctype html><meta charset=\"utf-8\"><title>tango insights</title><style>body{{font-family:ui-sans-serif,system-ui;margin:2em auto;max-width:52em;padding:0 1em;line-height:1.5}}h1,h2{{color:#333}}table{{border-collapse:collapse;width:100%;margin-bottom:1.5em}}td,th{{border-bottom:1px solid #ddd;padding:6px 10px;text-align:left}}td.num,th.num{{text-align:right;font-variant-numeric:tabular-nums}}.bar{{background:#6b8dd6;height:10px}}</style>\n<h1>tango 使用报告</h1><p>总花费 <b>${}</b> · 会话数 {}</p>\n{}\n{}",
            fixed4(total), by_session.len(),
            rows("按模型", "<tr><th>模型</th><th class=num>请求</th><th class=num>输入 tok</th><th class=num>输出 tok</th><th class=num>花费</th></tr>".to_string() + &models),
            rows("按会话", "<tr><th>会话</th><th>名称</th><th class=num>消息</th><th class=num>花费</th><th></th></tr>".to_string() + &sessions));
        let dir = crate::paths::tango_dir().join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!(
            "tango-insights-{}.html",
            &crate::session::iso_of(std::time::SystemTime::now())[..10]
        ));
        let _ = std::fs::write(&path, html);
        self.ok(cmd, json!({"path": path.to_string_lossy()}));
    }
}

impl Serve {
    /// /version: what is running. The install root holds bin/ (…/target/<profile>/x → repo).
    pub(super) fn version(&self, cmd: &Value) {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::canonicalize(p).ok());
        let root = exe
            .as_ref()
            .and_then(|p| {
                p.ancestors()
                    .find(|a| a.join("package.json").exists() || a.join(".git").exists())
                    .map(|a| a.to_path_buf())
            })
            .or_else(|| {
                exe.as_ref()
                    .and_then(|p| p.parent().map(|x| x.to_path_buf()))
            })
            .unwrap_or_default();
        let r = root.to_string_lossy().into_owned();
        let git = |a: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&r)
                .args(a)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let commit = if root.join(".git").exists() {
            git(&["log", "-1", "--format=%h %cs"])
        } else {
            String::new()
        };
        let dirty = !commit.is_empty()
            && !git(&["status", "--porcelain", "--untracked-files=no"]).is_empty();
        self.ok(cmd, json!({
            "version": VERSION, "protocol": PROTOCOL, "commit": if commit.is_empty() { Value::Null } else { json!(commit) }, "dirty": dirty,
            "node": "none (rust)", "platform": format!("{}-{}", crate::jsstr::node_platform(), match std::env::consts::ARCH { "aarch64" => "arm64", "x86_64" => "x64", "x86" => "ia32", a => a }), "root": r, "model": self.model()["id"],
        }));
    }
}
