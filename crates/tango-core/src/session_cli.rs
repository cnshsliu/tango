//! `tango --sessions …` filters and `tango sessions …` subcommands (list, gc, trash,
//! restore, purge). All of it runs on `session_index`; the TUI panel and the serve commands
//! use the same functions, so a session deleted here is the same trash operation there.

use crate::cli::{print_sessions, Args};
use crate::paths::tango_dir;
use crate::serve::sessions_dir;
use crate::session::SessionStore;
use crate::session_index as sidx;
use serde_json::{json, Value};
use std::io::Write;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn dim(s: &str) -> String {
    format!("\x1b[2m{s}\x1b[0m")
}

/// The manager pool for the CLI: every top-level session with its overlay marks, live flag
/// and idle days — the same rows the panel lists.
pub fn pool(now: i64) -> Vec<Value> {
    let dir = sessions_dir();
    let ov = sidx::overlay(&dir);
    let live: Vec<String> = crate::session_lock::live_session_locks()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let goals = tango_dir().join("goal");
    SessionStore::list(&dir, false)
        .into_iter()
        .filter(|s| s["parent"].is_null())
        .map(|s| {
            let id = s["id"].as_str().unwrap_or("").to_string();
            let mut r = sidx::with_overlay(s, &ov);
            r["live"] = json!(live.iter().any(|l| l == &id));
            r["hasGoal"] = json!(sidx::has_goal(&goals.join(format!("{id}.json"))));
            r["idleDays"] = json!(sidx::idle_days(&r, now));
            r
        })
        .collect()
}

/// Filters shared by `--sessions` and `sessions gc`. Returns rows, and leaves the filtering
/// logic in one place so a dry run and the real run always see the same set.
pub fn filtered(args: &Args, now: i64) -> Vec<Value> {
    let mut rows = pool(now);
    let state = args.state.as_deref().unwrap_or("");
    if state == "trash" {
        let mut rows: Vec<Value> = sidx::trash_list(&sessions_dir())
            .into_iter()
            .map(|s| {
                let mut r = s;
                r["idleDays"] = json!(sidx::idle_days(&r, now));
                r
            })
            .collect();
        if let Some(d) = args.idle {
            rows.retain(|r| r["idleDays"].as_f64().is_some_and(|x| x >= d));
        }
        return rows;
    }
    match state {
        "live" => rows.retain(|r| r["live"] == json!(true)),
        "closed" => rows.retain(|r| r["live"] != json!(true) && r["archived"] != json!(true)),
        "archived" => rows.retain(|r| r["archived"] == json!(true)),
        "pinned" => rows.retain(|r| r["pinned"] == json!(true)),
        _ => rows.retain(|r| r["archived"] != json!(true)),
    }
    if let Some(d) = args.idle {
        rows.retain(|r| r["idleDays"].as_f64().is_some_and(|x| x >= d));
    }
    if let Some(d) = args.since {
        rows.retain(|r| r["idleDays"].as_f64().is_some_and(|x| x <= d));
    }
    if let Some(cwd) = args.cwd.as_deref() {
        let p = std::path::Path::new(cwd);
        rows.retain(|r| {
            r["cwd"]
                .as_str()
                .is_some_and(|c| SessionStore::same_dir(c, p))
        });
    }
    if let Some(q) = args.search.as_deref().filter(|q| !q.is_empty()) {
        let q = q.to_lowercase();
        rows.retain(|r| {
            [
                r["id"].as_str().unwrap_or(""),
                r["name"].as_str().unwrap_or(""),
                r["alias"].as_str().unwrap_or(""),
                r["topic"].as_str().unwrap_or(""),
                r["cwd"].as_str().unwrap_or(""),
                r["branch"].as_str().unwrap_or(""),
            ]
            .join("\n")
            .to_lowercase()
            .contains(&q)
        });
    }
    let sort = args.sort.as_deref().unwrap_or("created");
    match sort {
        "activity" | "recent" => rows.sort_by(|a, b| {
            b["lastActivityAt"]
                .as_str()
                .unwrap_or("")
                .cmp(a["lastActivityAt"].as_str().unwrap_or(""))
        }),
        "messages" => rows.sort_by(|a, b| b["messages"].as_u64().cmp(&a["messages"].as_u64())),
        "size" => rows.sort_by(|a, b| b["size"].as_u64().cmp(&a["size"].as_u64())),
        _ => {} // list() already sorts by createdAt desc
    }
    rows
}

/// `tango --sessions [filters]`: without the new flags this prints exactly what it always
/// printed (same columns, same order, newest 40); the filters turn it into the manager list.
pub fn list_cmd(args: &Args) -> Result<i32, String> {
    let now = now_ms();
    let rows = filtered(args, now);
    if args.json {
        let out = json!(rows.iter().take(args.limit.unwrap_or(usize::MAX)).skip(args.offset.unwrap_or(0)).collect::<Vec<_>>());
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
        return Ok(0);
    }
    let legacy = args.idle.is_none()
        && args.since.is_none()
        && args.search.is_none()
        && args.state.is_none()
        && args.sort.is_none()
        && args.cwd.is_none()
        && args.limit.is_none()
        && args.offset.is_none();
    if legacy {
        let list: Vec<Value> = rows.into_iter().take(40).collect();
        print_sessions(&list);
        return Ok(0);
    }
    let start = args.offset.unwrap_or(0);
    let page = rows
        .into_iter()
        .skip(start)
        .take(args.limit.unwrap_or(usize::MAX));
    let list: Vec<Value> = page.collect();
    print_sessions(&list);
    if list.is_empty() {
        println!("{}", dim("no sessions match"));
    } else {
        let total_bytes: u64 = list.iter().filter_map(|r| r["size"].as_u64()).sum();
        println!(
            "{}",
            dim(&format!(
                "{} session(s), {:.1} MB{}",
                list.len(),
                total_bytes as f64 / 1e6,
                if start > 0 {
                    format!(" (from #{} of {})", start + 1, list.len())
                } else {
                    String::new()
                }
            ))
        );
    }
    Ok(0)
}

fn confirm(prompt: &str) -> bool {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return false;
    }
    eprint!("{prompt} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn excluded_text(excluded: &[(String, usize)]) -> String {
    excluded
        .iter()
        .map(|(r, n)| format!("{r}: {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `tango sessions gc --idle 7d [--cwd dir] [--dry-run|--trash|--purge] [--yes] [--json]`
pub fn gc(args: &Args, rest: &[String]) -> Result<i32, String> {
    let mut dry = true;
    let mut purge = false;
    let mut trash = false;
    let mut yes = args.yes;
    let mut keep_latest = true;
    for r in rest {
        match r.as_str() {
            "--dry-run" => dry = true,
            "--trash" => {
                dry = false;
                trash = true;
            }
            "--purge" => {
                dry = false;
                purge = true;
            }
            "--yes" | "-y" => yes = true,
            "--no-keep-latest" => keep_latest = false,
            other => return Err(format!("sessions gc: unknown argument \"{other}\"")),
        }
    }
    if args.idle.is_none() && args.since.is_none() && args.search.is_none() && args.cwd.is_none() {
        return Err(
            "sessions gc: say what to collect — at least one of --idle <days>, --since <days>, --search <text>, --cwd <dir>".into(),
        );
    }
    if trash && purge {
        return Err("sessions gc: --trash and --purge are one or the other".into());
    }
    let now = now_ms();
    let rows = filtered(args, now);
    let live: Vec<String> = crate::session_lock::live_session_locks()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let (kept, excluded) = sidx::guard(&rows, None, &live, keep_latest);
    let bytes: u64 = kept.iter().filter_map(|r| r["size"].as_u64()).sum();
    let ids: Vec<String> = kept
        .iter()
        .filter_map(|r| r["id"].as_str().map(String::from))
        .collect();
    let ex = excluded_text(&excluded);
    let plan = json!({
        "matched": rows.len(), "selected": ids.len(), "bytes": bytes,
        "excluded": excluded.iter().map(|(r, n)| json!({"reason": r, "count": n})).collect::<Vec<_>>(),
        "action": if purge { "purge" } else if trash { "trash" } else { "dry-run" },
        "sample": ids.iter().take(5).collect::<Vec<_>>(),
    });
    if args.json {
        println!("{}", serde_json::to_string(&plan).unwrap_or_default());
    }
    if dry {
        if !args.json {
            println!(
                "would trim {} session(s), {:.1} MB (matched {}){}",
                ids.len(),
                bytes as f64 / 1e6,
                rows.len(),
                if ex.is_empty() { String::new() } else { format!(" · excluded {ex}") }
            );
            for id in ids.iter().take(10) {
                println!("  {id}");
            }
            if ids.len() > 10 {
                println!("  … and {} more", ids.len() - 10);
            }
            println!("{}", dim("dry run: add --trash (to the recycle bin) or --purge --yes (permanent)"));
        }
        return Ok(0);
    }
    if purge {
        if !yes {
            let ok = confirm(&format!(
                "PERMANENTLY delete {} session(s), {:.1} MB? This cannot be undone.",
                ids.len(),
                bytes as f64 / 1e6
            ));
            if !ok {
                return Err("sessions gc: not confirmed (pass --yes to confirm without a terminal)".into());
            }
        }
        let (n, b) = sidx::purge_sessions(&sessions_dir(), &ids)?;
        if !args.json {
            println!("permanently deleted {n} session(s), {:.1} MB{}", b as f64 / 1e6, if ex.is_empty() { String::new() } else { format!(" · excluded {ex}") });
        }
        return Ok(0);
    }
    // --trash: the default real action
    let v = sidx::trash(&sessions_dir(), &ids)?;
    if !args.json {
        println!(
            "moved {} session(s) to the recycle bin, {:.1} MB · undo with `tango sessions restore --last`{}",
            v["moved"],
            v["bytes"].as_u64().unwrap_or(0) as f64 / 1e6,
            if ex.is_empty() { String::new() } else { format!(" · excluded {ex}") }
        );
    }
    Ok(0)
}

/// `tango sessions …`
pub fn sessions_cmd(args: &Args, rest: &[String]) -> Result<i32, String> {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    match sub {
        "" | "list" => {
            if !rest.is_empty() {
                // tolerate `list` as the explicit subcommand
                return list_cmd(args);
            }
            list_cmd(args)
        }
        "gc" => gc(args, &rest[1..]),
        "trash" => {
            let ids: Vec<String> = rest[1..]
                .iter()
                .filter(|a| !a.starts_with('-'))
                .map(|a| crate::serve::resolve_session_id(a))
                .collect::<Result<Vec<_>, _>>()?;
            if ids.is_empty() {
                return Err("sessions trash: which session? give an id or alias".into());
            }
            let v = sidx::trash(&sessions_dir(), &ids)?;
            println!("moved {} session(s) to the recycle bin", v["moved"]);
            Ok(0)
        }
        "restore" => {
            let last = rest.get(1).map(String::as_str) == Some("--last") || rest.len() == 1;
            if last {
                let v = sidx::undo_last(&sessions_dir())?;
                match v["op"].as_str() {
                    Some("trash") => println!("restored {} session(s)", v["restored"]),
                    Some("archive") => println!("undid archive of {} session(s)", v["restored"]),
                    Some(other) => println!("nothing to restore (last op: {other})"),
                    None => println!("nothing to restore"),
                }
                return Ok(0);
            }
            let id = rest.get(1).cloned().unwrap_or_default();
            let from = sidx::trash_dir(&sessions_dir()).join(format!("{id}.jsonl"));
            let to = sessions_dir().join(format!("{id}.jsonl"));
            if from.is_file() && std::fs::rename(&from, &to).is_ok() {
                println!("restored {id}");
                Ok(0)
            } else {
                Err(format!("not in the recycle bin: {id}"))
            }
        }
        "purge" => {
            let mut from_trash = false;
            let mut expired = false;
            let mut days: Option<u64> = None;
            let mut ids: Vec<String> = Vec::new();
            let mut it = rest[1..].iter();
            while let Some(a) = it.next() {
                if a == "--trash" {
                    from_trash = true;
                } else if a == "--expired" {
                    expired = true;
                } else if a == "--days" {
                    days = it.next().and_then(|v| sidx::parse_days(v));
                    if days.is_none() {
                        return Err("sessions purge: --days expects a day count like 30d".into());
                    }
                } else if a == "--yes" || a == "-y" {
                    // already confirmed by passing --yes
                } else if !a.starts_with('-') {
                    ids.push(a.clone());
                }
            }
            if expired {
                // the retention cleanup by hand: default is trashRetentionDays (30), 0 = keep
                let d = days.unwrap_or_else(sidx::trash_retention_days);
                let (n, b) = sidx::purge_expired(&sessions_dir(), d);
                println!(
                    "removed {n} expired session(s), {:.1} MB (kept {} days)",
                    b as f64 / 1e6,
                    d
                );
                return Ok(0);
            }
            if ids.is_empty() {
                return Err("sessions purge: give session id(s) in the recycle bin (--trash), or --expired [--days N]".into());
            }
            if !from_trash {
                return Err("sessions purge: name the ids with --trash (they are in the recycle bin)".into());
            }
            let (n, b) = sidx::purge_trash(&sessions_dir(), &ids)?;
            println!("permanently deleted {n} session(s), {:.1} MB", b as f64 / 1e6);
            Ok(0)
        }
        "cleanup" => {
            // the /storage panel from the shell: dry-run by default, --apply deletes
            let mut apply = false;
            let mut cats: Vec<String> = Vec::new();
            for a in &rest[1..] {
                if a == "--apply" {
                    apply = true;
                } else if a == "--dry-run" {
                    apply = false;
                } else if !a.starts_with('-') {
                    cats.push(a.clone());
                }
            }
            if cats.is_empty() {
                cats.push("all".to_string());
            }
            let dir = sessions_dir();
            let now = crate::cleanup::now_ms();
            if !apply {
                let p = crate::cleanup::plan(&dir, None, now);
                if args.json {
                    println!("{}", serde_json::to_string(&p).unwrap_or_default());
                    return Ok(0);
                }
                for c in p["categories"].as_array().cloned().unwrap_or_default() {
                    let id = c["id"].as_str().unwrap_or("");
                    if !cats.contains(&"all".to_string()) && !cats.contains(&id.to_string()) {
                        continue;
                    }
                    println!(
                        "  {:<10} {:>4}  {:>7.1} MB",
                        id,
                        c["count"].as_u64().unwrap_or(0),
                        c["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                    );
                    for it in c["items"].as_array().cloned().unwrap_or_default() {
                        println!(
                            "      {}  {:.1} MB",
                            it["id"].as_str().unwrap_or(""),
                            it["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                        );
                    }
                }
                println!(
                    "{}",
                    dim(&format!(
                        "dry run: {} item(s), {:.1} MB — add --apply to delete",
                        p["count"].as_u64().unwrap_or(0),
                        p["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                    ))
                );
                return Ok(0);
            }
            let r = crate::cleanup::apply(&dir, None, &cats, now);
            if args.json {
                println!("{}", serde_json::to_string(&r).unwrap_or_default());
            } else {
                for (k, v) in r["removed"].as_object().into_iter().flatten() {
                    let n = v["count"].as_u64().unwrap_or(0);
                    if n > 0 {
                        println!(
                            "  cleaned {k}: {n} item(s), {:.1} MB",
                            v["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                        );
                    }
                }
                println!(
                    "cleaned {} item(s), {:.1} MB",
                    r["count"].as_u64().unwrap_or(0),
                    r["bytes"].as_u64().unwrap_or(0) as f64 / 1e6
                );
            }
            Ok(0)
        }
        "help" | "--help" | "-h" => {
            println!("tango sessions — the session manager from the shell");
            println!("  tango sessions list [--idle 7d] [--since 7d] [--state live|closed|archived|trash|pinned] [--cwd dir] [--search text] [--sort activity|created|messages|size] [--json]");
            println!("  tango sessions gc --idle 7d [--cwd dir] [--dry-run | --trash | --purge --yes] [--no-keep-latest]");
            println!("  tango sessions trash <id|alias>…");
            println!("  tango sessions restore --last | <id>");
            println!("  tango sessions purge --trash <id>… | --expired [--days N]");
            println!("  tango sessions cleanup [--apply] [empty|trash|snapshots|locks|goals|all…]");
            Ok(0)
        }
        other => Err(format!(
            "sessions: unknown subcommand \"{other}\" (list | gc | trash | restore | purge | cleanup | help)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::parse_args;

    fn args(argv: &[&str]) -> Args {
        parse_args(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn parse_sessions_flags() {
        let a = args(&["--sessions", "--idle", "7d", "--state", "closed", "--limit", "5", "--json"]);
        assert!(a.list_sessions);
        assert_eq!(a.idle, Some(7.0));
        assert_eq!(a.state.as_deref(), Some("closed"));
        assert_eq!(a.limit, Some(5));
        assert!(a.json);
        let e = parse_args(&["--sessions".to_string(), "--idle".to_string(), "week".to_string()]).unwrap_err();
        assert!(e.contains("--idle"), "{e}");
        let e = parse_args(&["--sessions".to_string(), "--state".to_string(), "gone".to_string()]).unwrap_err();
        assert!(e.contains("--state"), "{e}");
        let a = args(&["sessions", "gc", "--idle", "7d", "--trash"]);
        assert_eq!(a.sessions.as_deref(), Some(&["gc".to_string(), "--trash".to_string()][..]));
        assert!(a.idle == Some(7.0));
    }

    fn write_session(dir: &std::path::Path, id: &str, cwd: &str, created: &str, last: &str) {
        let meta = json!({"kind":"meta","id":id,"createdAt":created,"cwd":cwd,"branch":"main"});
        let u = json!({"kind":"message","ts":last,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}});
        std::fs::write(dir.join(format!("{id}.jsonl")), format!("{meta}\n{u}\n")).unwrap();
    }

    #[test]
    fn gc_idle_trashes_with_guard_rails_and_restores() {
        let home = std::env::temp_dir().join(format!("tango-scli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let _g = crate::env_guard();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &home);
        // two old sessions in /a (newest stays as the project's latest), one old in /b,
        // one old pinned, one fresh
        write_session(&dir, "aaa1", "/a", "2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        write_session(&dir, "aaa2", "/a", "2026-11-03T00:00:00Z", "2026-11-03T00:00:00Z");
        write_session(&dir, "bbb1", "/b", "2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        write_session(&dir, "pin1", "/c", "2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        // fresh = relative to now, not a literal date: a hard-coded "recent" day becomes an
        // idle one a week later and the whole test (plus every ENV_MUTEX holder behind it)
        // fails on the calendar alone
        let now_iso = crate::session::iso_of(std::time::SystemTime::now());
        write_session(&dir, "new1", "/d", &now_iso, &now_iso);
        sidx::overlay_set(&dir, "pin1", "pinned", json!(true)).unwrap();
        let a = args(&["sessions", "gc", "--idle", "7d", "--trash"]);
        assert_eq!(gc(&a, &["--trash".to_string()]).unwrap(), 0);
        assert!(!dir.join("aaa1.jsonl").exists(), "oldest in /a is trimmed");
        assert!(dir.join("aaa2.jsonl").exists(), "project's newest stays");
        assert!(dir.join("bbb1.jsonl").exists(), "/b has one session: it stays as latest");
        assert!(dir.join("pin1.jsonl").exists(), "pinned stays");
        assert!(dir.join("new1.jsonl").exists(), "fresh stays");
        // without the per-project guard, both /a and /b sessions match; pinned and fresh do not
        let a = args(&["sessions", "gc", "--idle", "7d", "--no-keep-latest", "--trash"]);
        assert_eq!(gc(&a, &["--trash".to_string(), "--no-keep-latest".to_string()]).unwrap(), 0);
        assert!(!dir.join("aaa2.jsonl").exists());
        assert!(!dir.join("bbb1.jsonl").exists());
        assert!(dir.join("pin1.jsonl").exists(), "pinned is never bulk-deleted");
        assert!(dir.join("new1.jsonl").exists(), "fresh is not idle");
        // restore puts the last trash op back (aaa2 + bbb1)
        let a = args(&["sessions", "restore", "--last"]);
        assert_eq!(sessions_cmd(&a, &["restore".to_string(), "--last".to_string()]).unwrap(), 0);
        assert!(dir.join("aaa2.jsonl").exists());
        assert!(dir.join("bbb1.jsonl").exists());
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn gc_refuses_to_run_without_a_selector() {
        let a = args(&["sessions", "gc"]);
        let e = gc(&a, &[]).unwrap_err();
        assert!(e.contains("--idle"), "{e}");
    }
}
