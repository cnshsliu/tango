//! Session manager (phase 1): the filterable/paginated list, detail, pin/tag/archive,
//! trash / restore / purge, bulk actions with guard rails. All of it works on the index and
//! overlay in `session_index`; this module only interprets the serve command and shapes rows.

use super::cmds::arg;
use super::*;
use crate::session_index as sidx;
use serde_json::{json, Value};

fn s_arg(cmd: &Value, key: &str) -> String {
    cmd[key].as_str().unwrap_or("").to_string()
}

/// `[(reason, count)]` as the JSON the frames carry: `[{"reason": …, "count": …}]`.
fn ex_json(excluded: &[(String, usize)]) -> Value {
    json!(excluded
        .iter()
        .map(|(r, n)| json!({"reason": r, "count": n}))
        .collect::<Vec<_>>())
}

impl Serve {
    fn live_ids(&self) -> Vec<String> {
        crate::session_lock::live_session_locks()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    /// USD cost of a summary from its per-model token totals; `known = false` when any model
    /// it used has no price table (the row then shows unpriced, not $0.00).
    fn summary_cost(&self, s: &Value) -> (f64, bool) {
        let mut total = 0.0f64;
        let mut known = true;
        for (mid, u) in s["usageByModel"].as_object().into_iter().flatten() {
            match self.priced.iter().find(|p| p["id"] == mid.as_str()) {
                Some(spec) if crate::cost::priced(spec) => {
                    total += crate::cost::cost_usd(spec, u);
                }
                _ => known = false,
            }
        }
        (total, known)
    }

    /// Every top-level session summary (with overlay marks and live/goal flags), newest
    /// `createdAt` first — the pool all filters draw from.
    fn manager_pool(&self) -> Vec<Value> {
        let dir = sessions_dir();
        let ov = sidx::overlay(&dir);
        let live = self.live_ids();
        let goals = crate::paths::tango_dir().join("goal");
        SessionStore::list(&dir, false)
            .into_iter()
            .filter(|s| s["parent"].is_null())
            .map(|s| {
                let id = s["id"].as_str().unwrap_or("").to_string();
                let mut r = sidx::with_overlay(s, &ov);
                r["live"] = json!(live.iter().any(|l| l == &id));
                r["hasGoal"] = json!(sidx::has_goal(&goals.join(format!("{id}.json"))));
                r
            })
            .collect()
    }

    fn rows_from(&self, list: Vec<Value>, now: f64, my_id: &str) -> Vec<Value> {
        list.iter()
            .map(|s| {
                let created = s["createdAt"].as_str().unwrap_or("");
                let (cost, known) = self.summary_cost(s);
                let idle = sidx::idle_days(s, now as i64);
                let mut r = json!({
                    "id": s["id"], "createdAt": crate::jsstr::take16(created, 16),
                    "ago": crate::session::relative_time(created, now),
                    "branch": s["branch"].as_str().unwrap_or(""),
                    "messages": s["messages"], "cwd": s["cwd"],
                    "name": s["name"].as_str().unwrap_or(""),
                    "topic": s["topic"].as_str().unwrap_or(""),
                    "current": s["id"].as_str() == Some(my_id),
                    "lastActivityAt": s["lastActivityAt"],
                    "idleDays": idle.map(|d| (d * 10.0).round() / 10.0),
                    "tokens": s["tokens"],
                    "costUsd": cost,
                    "costKnown": known,
                    "pinned": s["pinned"], "archived": s["archived"], "tags": s["tags"],
                    "live": s["live"], "hasGoal": s["hasGoal"],
                    "size": s["size"], "health": s["health"],
                    "usageByModel": s["usageByModel"],
                });
                if let Some(a) = s["alias"].as_str().filter(|a| !a.is_empty()) {
                    r["alias"] = json!(a);
                }
                r
            })
            .collect()
    }

    /// Filters shared by `sessions` and the bulk actions: everything is optional.
    fn apply_filters(&self, rows: Vec<Value>, cmd: &Value, now: f64) -> Vec<Value> {
        let mut out = rows;
        if let Some(days) = cmd["idleDays"].as_f64() {
            out.retain(|r| r["idleDays"].as_f64().is_some_and(|d| d >= days));
        }
        if let Some(days) = cmd["sinceDays"].as_f64() {
            out.retain(|r| {
                r["idleDays"].as_f64().is_some_and(|d| d <= days)
                    || sidx::days_since(r["createdAt"].as_str().unwrap_or(""), now as i64)
                        .is_some_and(|d| d <= days)
            });
        }
        let state = s_arg(cmd, "state");
        let include_archived = cmd["includeArchived"] == json!(true) || state == "archived";
        match state.as_str() {
            "live" => out.retain(|r| r["live"] == json!(true)),
            "closed" => out.retain(|r| r["live"] != json!(true) && r["archived"] != json!(true)),
            "archived" => out.retain(|r| r["archived"] == json!(true)),
            "pinned" => out.retain(|r| r["pinned"] == json!(true)),
            _ => {
                if !include_archived {
                    out.retain(|r| r["archived"] != json!(true));
                }
            }
        }
        let cwd = s_arg(cmd, "cwdFilter");
        if !cwd.is_empty() {
            let path = std::path::Path::new(&cwd);
            out.retain(|r| {
                r["cwd"]
                    .as_str()
                    .is_some_and(|c| SessionStore::same_dir(c, path))
            });
        }
        let branch = s_arg(cmd, "branchFilter");
        if !branch.is_empty() {
            out.retain(|r| r["branch"].as_str() == Some(branch.as_str()));
        }
        let model = s_arg(cmd, "modelFilter");
        if !model.is_empty() {
            out.retain(|r| {
                r["usageByModel"]
                    .as_object()
                    .is_some_and(|m| m.keys().any(|k| k.contains(model.as_str())))
            });
        }
        let tag = s_arg(cmd, "tagFilter");
        if !tag.is_empty() {
            out.retain(|r| {
                r["tags"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t.as_str() == Some(tag.as_str())))
            });
        }
        let search = s_arg(cmd, "search").to_lowercase();
        if !search.is_empty() {
            out.retain(|r| {
                let hay = [
                    r["id"].as_str().unwrap_or(""),
                    r["name"].as_str().unwrap_or(""),
                    r["alias"].as_str().unwrap_or(""),
                    r["topic"].as_str().unwrap_or(""),
                    r["cwd"].as_str().unwrap_or(""),
                    r["branch"].as_str().unwrap_or(""),
                ]
                .join("\n")
                    .to_lowercase();
                let tags = r["tags"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_lowercase()
                    })
                    .unwrap_or_default();
                hay.contains(&search) || tags.contains(&search)
            });
        }
        out
    }

    fn sort_rows(&self, rows: &mut [Value], sort: &str) {
        match sort {
            "activity" | "recent" => rows.sort_by(|a, b| {
                let ka = a["lastActivityAt"]
                    .as_str()
                    .or_else(|| a["createdAt"].as_str())
                    .unwrap_or("");
                let kb = b["lastActivityAt"]
                    .as_str()
                    .or_else(|| b["createdAt"].as_str())
                    .unwrap_or("");
                kb.cmp(ka)
            }),
            "messages" => rows.sort_by(|a, b| {
                b["messages"]
                    .as_u64()
                    .cmp(&a["messages"].as_u64())
            }),
            "cost" => rows.sort_by(|a, b| {
                b["costUsd"]
                    .as_f64()
                    .partial_cmp(&a["costUsd"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            "size" => rows.sort_by(|a, b| b["size"].as_u64().cmp(&a["size"].as_u64())),
            _ => rows.sort_by(|a, b| {
                b["createdAt"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(a["createdAt"].as_str().unwrap_or(""))
            }),
        }
    }

    /// `sessions`: the manager's list. Compatible with the old frame (`sessions`, rows with
    /// id/createdAt/ago/branch/messages/cwd/name/topic/current, newest 40 by createdAt) and
    /// adds filters, sorting, pagination and the manager columns.
    pub(super) fn sessions(&self, cmd: &Value) {
        let now = now_ms() as f64;
        let my_id = self.st().id.clone();
        let state = s_arg(cmd, "state");
        let mut rows = if state == "trash" {
            let pool = sidx::trash_list(&sessions_dir())
                .into_iter()
                .filter(|s| s["parent"].is_null())
                .collect::<Vec<_>>();
            let rows = self.rows_from(pool, now, &my_id);
            let rows = self.apply_filters(rows, &Value::Null, now);
            rows
        } else {
            let pool = self.manager_pool();
            let mut rows = self.rows_from(pool, now, &my_id);
            if cmd["live"] == json!(true) && s_arg(cmd, "state").is_empty() {
                let live: Vec<String> = self.live_ids();
                rows.retain(|r| {
                    r["id"]
                        .as_str()
                        .is_some_and(|id| live.iter().any(|l| l == id))
                });
            }
            self.apply_filters(rows, cmd, now)
        };
        let sort = s_arg(cmd, "sort");
        let sort = if sort.is_empty() { "created".into() } else { sort };
        self.sort_rows(&mut rows, &sort);
        let total = rows.len();
        let limit = cmd["limit"].as_u64().unwrap_or(40) as usize;
        let offset = cmd["offset"].as_u64().unwrap_or(0) as usize;
        let page: Vec<Value> = rows.into_iter().skip(offset).take(limit).collect();
        self.ok(
            cmd,
            json!({"sessions": page, "total": total, "limit": limit, "offset": offset}),
        );
    }

    /// `session_detail`: everything about one session the detail pane shows.
    pub(super) fn manager_cmds(&self, cmd: &Value, name: &str) -> bool {
        match name {
            "session_detail" => {
                let id = match resolve_session_id(&arg(cmd, "session")) {
                    Ok(id) => id,
                    Err(e) => {
                        self.fail(cmd, e);
                        return true;
                    }
                };
                let dir = sessions_dir();
                let pool = self.manager_pool();
                let Some(row) = pool.into_iter().find(|r| r["id"] == id.as_str()) else {
                    self.fail(cmd, format!("session not found: {id}"));
                    return true;
                };
                let now = now_ms() as f64;
                let mut detail = self.rows_from(vec![row.clone()], now, &self.st().id).remove(0);
                detail["models"] = row["models"].clone();
                detail["forkOf"] = row["forkOf"].clone();
                detail["parent"] = row["parent"].clone();
                detail["model"] = row["model"].clone();
                // git snapshots of this session
                let snap_dir = crate::paths::tango_dir().join("snapshots");
                detail["snapshots"] = json!(crate::git_snapshot::snapshot_inventory(&snap_dir)
                    .iter()
                    .filter(|s| s.id.as_str() == id.as_str())
                    .count());
                // the goal text, when one is set
                let gf = crate::paths::tango_dir().join("goal").join(format!("{id}.json"));
                detail["goalText"] = std::fs::read_to_string(&gf)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v["text"].as_str().map(String::from))
                    .map(Value::String)
                    .unwrap_or(Value::Null);
                // lock file: who holds it
                let lock = crate::paths::tango_dir()
                    .join("locks")
                    .join("sessions")
                    .join(format!("{id}.json"));
                detail["lockPid"] = std::fs::read_to_string(&lock)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v["pid"].as_u64().map(|p| json!(p)))
                    .unwrap_or(Value::Null);
                detail["path"] = json!(dir.join(format!("{id}.jsonl")).to_string_lossy());
                self.ok(cmd, json!({"session": detail}));
            }
            "session_archive" => {
                let r = resolve_session_id(&arg(cmd, "session")).and_then(|id| {
                    let on = cmd["archived"].as_bool().unwrap_or(true);
                    let before = sidx::overlay(&sessions_dir())["archived"].get(&id).is_some();
                    sidx::overlay_set(&sessions_dir(), &id, "archived", json!(on))
                        .map(|_| (id, on, before))
                });
                match r {
                    Ok((id, on, before)) => {
                        if let Err(e) = sidx::record_archive(&sessions_dir(), &[(id.clone(), before)]) {
                            self.fail(cmd, e);
                            return true;
                        }
                        self.ok(cmd, json!({"session": id, "archived": on}))
                    }
                    Err(e) => self.fail(cmd, e),
                }
            }
            "session_pin" => {
                let r = resolve_session_id(&arg(cmd, "session")).and_then(|id| {
                    let on = cmd["pinned"].as_bool().unwrap_or(true);
                    sidx::overlay_set(&sessions_dir(), &id, "pinned", json!(on))
                        .map(|_| (id, on))
                });
                match r {
                    Ok((id, on)) => self.ok(cmd, json!({"session": id, "pinned": on})),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "session_tags" => {
                let r = resolve_session_id(&arg(cmd, "session")).and_then(|id| {
                    let tags = cmd["tags"].clone();
                    sidx::overlay_set(&sessions_dir(), &id, "tags", tags).map(|v| (id, v))
                });
                match r {
                    Ok((id, v)) => self.ok(cmd, json!({"session": id, "tags": v["tags"]})),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "session_trash" => {
                let mut ids: Vec<String> = Vec::new();
                for s in cmd["sessions"].as_array().cloned().unwrap_or_default() {
                    match resolve_session_id(s.as_str().unwrap_or("")) {
                        Ok(id) => ids.push(id),
                        Err(e) => {
                            self.fail(cmd, e);
                            return true;
                        }
                    }
                }
                match sidx::trash(&sessions_dir(), &ids) {
                    Ok(v) => self.ok(cmd, v),
                    Err(e) => self.fail(cmd, e),
                }
            }
            "session_restore" => {
                // one id back from the trash, or `last` (the newest trash op)
                match cmd["session"].as_str() {
                    Some(id) if !id.is_empty() => {
                        let from = sidx::trash_dir(&sessions_dir()).join(format!("{id}.jsonl"));
                        let to = sessions_dir().join(format!("{id}.jsonl"));
                        if from.is_file() && std::fs::rename(&from, &to).is_ok() {
                            self.ok(cmd, json!({"restored": 1, "session": id}))
                        } else {
                            self.fail(cmd, format!("not in the trash: {id}"))
                        }
                    }
                    _ => match sidx::undo_last(&sessions_dir()) {
                        Ok(v) => self.ok(cmd, v),
                        Err(e) => self.fail(cmd, e),
                    },
                }
            }
            "session_undo" => match sidx::undo_last(&sessions_dir()) {
                Ok(v) => self.ok(cmd, v),
                Err(e) => self.fail(cmd, e),
            },
            "session_purge" => {
                let mut ids: Vec<String> = Vec::new();
                for s in cmd["sessions"].as_array().cloned().unwrap_or_default() {
                    let s = s.as_str().unwrap_or("").to_string();
                    if s.is_empty() {
                        continue;
                    }
                    ids.push(s);
                }
                if cmd["fromTrash"] == json!(true) {
                    match sidx::purge_trash(&sessions_dir(), &ids) {
                        Ok((n, b)) => self.ok(cmd, json!({"purged": n, "bytes": b})),
                        Err(e) => self.fail(cmd, e),
                    }
                } else {
                    // live files: the guard rails apply here too (never the current or live one)
                    let live = self.live_ids();
                    let pool = self.manager_pool();
                    let picked: Vec<Value> = pool
                        .into_iter()
                        .filter(|r| r["id"].as_str().is_some_and(|id| ids.iter().any(|x| x == id)))
                        .collect();
                    let (kept, excluded) = sidx::guard(&picked, Some(&self.st().id), &live, false);
                    let kept_ids: Vec<String> = kept
                        .iter()
                        .filter_map(|r| r["id"].as_str().map(String::from))
                        .collect();
                    match sidx::purge_sessions(&sessions_dir(), &kept_ids) {
                        Ok((n, b)) => self.ok(
                            cmd,
                            json!({"purged": n, "bytes": b, "excluded": ex_json(&excluded)}),
                        ),
                        Err(e) => self.fail(cmd, e),
                    }
                }
            }
            "sessions_bulk" => {
                // action over the filter's matches, with the guard rails; dryRun shows the plan
                let now = now_ms() as f64;
                let action = s_arg(cmd, "action");
                let dry = cmd["dryRun"] == json!(true) || cmd["dryRun"].is_null();
                let keep_latest = cmd["keepLatest"] != json!(false);
                let pool = self.manager_pool();
                let rows = self.rows_from(pool.clone(), now, &self.st().id);
                // the filter runs on the rows; the guard wants the summaries (pinned etc. are
                // on both), so keep the summary by id
                let mut targets = self.apply_filters(rows, cmd, now);
                // include archived when the caller asked for them (archive/delete of the set)
                if cmd["includeArchived"] == json!(true) {
                    let mut rows2 = self.rows_from(pool.clone(), now, &self.st().id);
                    rows2.retain(|r| r["archived"] == json!(true));
                    rows2 = self.apply_filters(rows2, &Value::Null, now);
                    targets.extend(rows2);
                }
                let live = self.live_ids();
                let targets: Vec<Value> = targets
                    .into_iter()
                    .filter(|r| r["parent"].is_null())
                    .collect();
                let (kept, excluded) = if action == "unarchive" {
                    (targets.clone(), Vec::new())
                } else {
                    sidx::guard(&targets, Some(&self.st().id), &live, keep_latest && action != "archive")
                };
                let ids: Vec<String> = kept
                    .iter()
                    .filter_map(|r| r["id"].as_str().map(String::from))
                    .collect();
                let bytes: u64 = kept.iter().filter_map(|r| r["size"].as_u64()).sum();
                let plan = json!({
                    "action": action, "matched": targets.len(), "selected": ids.len(), "bytes": bytes,
                    "excluded": ex_json(&excluded), "dryRun": dry,
                    "sample": ids.iter().take(5).collect::<Vec<_>>(),
                });
                if dry {
                    self.ok(cmd, plan);
                    return true;
                }
                let dir = sessions_dir();
                match action.as_str() {
                    "trash" => match sidx::trash(&dir, &ids) {
                        Ok(v) => self.ok(cmd, json!({"action": "trash", "trashed": v["moved"], "bytes": v["bytes"], "excluded": ex_json(&excluded)})),
                        Err(e) => self.fail(cmd, e),
                    },
                    "archive" | "unarchive" => {
                        let on = action == "archive";
                        let mut before = Vec::new();
                        for id in &ids {
                            let was = sidx::overlay(&dir)["archived"].get(id).is_some();
                            if let Err(e) = sidx::overlay_set(&dir, id, "archived", json!(on)) {
                                self.fail(cmd, e);
                                return true;
                            }
                            before.push((id.clone(), was));
                        }
                        if let Err(e) = sidx::record_archive(&dir, &before) {
                            self.fail(cmd, e);
                            return true;
                        }
                        self.ok(cmd, json!({"action": action, "archived": ids.len(), "excluded": ex_json(&excluded)}))
                    }
                    "purge" => match sidx::purge_sessions(&dir, &ids) {
                        Ok((n, b)) => self.ok(cmd, json!({"action": "purge", "purged": n, "bytes": b, "excluded": ex_json(&excluded)})),
                        Err(e) => self.fail(cmd, e),
                    },
                    other => {
                        self.fail(cmd, format!("sessions_bulk: unknown action \"{other}\" (trash | archive | unarchive | purge)"));
                    }
                }
            }
            "cleanup_plan" => {
                // the /storage panel's dry-run: empty sessions, expired trash, orphan
                // snapshots/locks/goals, with counts, bytes and the first items
                let p = crate::cleanup::plan(
                    &sessions_dir(),
                    Some(&self.st().id),
                    crate::cleanup::now_ms(),
                );
                self.ok(cmd, p);
            }
            "cleanup_run" => {
                let cats: Vec<String> = cmd["categories"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    })
                    .filter(|v: &Vec<String>| !v.is_empty())
                    .unwrap_or_else(|| vec!["all".to_string()]);
                let r = crate::cleanup::apply(
                    &sessions_dir(),
                    Some(&self.st().id),
                    &cats,
                    crate::cleanup::now_ms(),
                );
                self.ok(cmd, r);
            }
            "sessions_rebuild" => {
                let n = sidx::rebuild(&sessions_dir());
                self.ok(cmd, json!({"entries": n}));
            }
            _ => return false,
        }
        true
    }
}
