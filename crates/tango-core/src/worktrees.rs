//! Port of src/core/worktrees.ts: managed git worktrees under <tango>/worktrees/<name> on tango/<name>.
use serde_json::{json, Value};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::process::Command;

fn registry_file() -> PathBuf {
    crate::paths::tango_dir().join("worktrees.json")
}
pub fn worktree_root() -> PathBuf {
    crate::paths::tango_dir().join("worktrees")
}

struct Git {
    ok: bool,
    out: String,
    err: String,
}

fn git(cwd: &str, args: &[&str]) -> Git {
    // TS uses a 15s spawnSync timeout; git calls here are local and short
    match Command::new("git").args(args).current_dir(cwd).output() {
        Ok(o) => Git {
            ok: o.status.success(),
            out: crate::jsstr::trim(&String::from_utf8_lossy(&o.stdout)).to_string(),
            err: crate::jsstr::trim(&String::from_utf8_lossy(&o.stderr)).to_string(),
        },
        Err(_) => Git {
            ok: false,
            out: String::new(),
            err: String::new(),
        },
    }
}

fn read_registry() -> Vec<Value> {
    std::fs::read_to_string(registry_file())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// JSON.stringify(v, null, 2)
pub fn pretty(v: &Value) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    serde::Serialize::serialize(v, &mut ser).unwrap();
    let s = String::from_utf8(buf).unwrap();
    // serde prints [] / {} for empty containers just like JSON.stringify
    s
}

fn write_registry(entries: &[Value]) -> Result<(), String> {
    std::fs::create_dir_all(crate::paths::tango_dir()).map_err(|e| e.to_string())?;
    let tmp = PathBuf::from(format!("{}.tmp", registry_file().to_string_lossy()));
    std::fs::write(&tmp, pretty(&Value::Array(entries.to_vec()))).map_err(|e| e.to_string())?;
    crate::fs_retry::rename_retry(&tmp, &registry_file()).map_err(|e| e.to_string())
}

pub fn is_git_repo(cwd: &str) -> bool {
    git(cwd, &["rev-parse", "--git-dir"]).ok
}

fn valid_name(name: &str) -> bool {
    let n = name.chars().count();
    (1..=40).contains(&n)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn worktree_create(cwd: &str, name: &str, base: Option<&str>) -> Result<Value, String> {
    if !valid_name(name) {
        return Err(format!("worktree name must be [a-zA-Z0-9._-]: {name}"));
    }
    let entries = read_registry();
    if entries.iter().any(|e| e["name"] == name) {
        return Err(format!("worktree already exists: {name}"));
    }
    let path = worktree_root().join(name);
    let ps = path.to_string_lossy().into_owned();
    if path.exists() {
        return Err(format!("worktree path already taken: {ps}"));
    }
    let branch = format!("tango/{name}");
    let r = git(
        cwd,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &ps,
            base.unwrap_or("HEAD"),
        ],
    );
    if !r.ok {
        return Err(format!(
            "git worktree add: {}",
            if r.err.is_empty() { &r.out } else { &r.err }
        ));
    }
    let entry = json!({ "name": name, "path": ps, "branch": branch, "createdAt": crate::session::iso_of(std::time::SystemTime::now()) });
    let mut all = entries;
    all.push(entry.clone());
    write_registry(&all)?;
    Ok(entry)
}

pub fn worktree_list() -> Vec<Value> {
    read_registry()
        .into_iter()
        .map(|mut e| {
            let st = git(e["path"].as_str().unwrap_or(""), &["status", "--porcelain"]);
            let dirty = if st.ok {
                st.out.split('\n').filter(|l| !l.is_empty()).count() as i64
            } else {
                -1
            };
            if let Some(o) = e.as_object_mut() {
                o.insert("dirty".into(), json!(dirty));
            }
            e
        })
        .collect()
}

/// Live sessions whose working directory (latest meta cwd, else the lock's) is inside `path`.
pub fn sessions_in_dir(path: &str) -> Vec<(String, u32)> {
    let Ok(root) = std::fs::canonicalize(path) else {
        return vec![];
    };
    let root = root.to_string_lossy().into_owned();
    let prefix = if root.ends_with(MAIN_SEPARATOR) {
        root.clone()
    } else {
        format!("{root}{MAIN_SEPARATOR}")
    };
    let mut found = Vec::new();
    for (sid, lock) in crate::session_lock::live_session_locks() {
        let mut cwd = lock["cwd"].clone();
        if let Ok(store) = crate::session::SessionStore::open(&crate::paths::sessions_dir(), &sid) {
            if let Some(c) = store
                .meta()
                .and_then(|m| m.get("cwd").cloned())
                .filter(|c| !c.is_null())
            {
                cwd = c;
            }
        }
        let Some(c) = cwd.as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        let Ok(real) = std::fs::canonicalize(c) else {
            continue;
        };
        let real = real.to_string_lossy().into_owned();
        if real == root || real.starts_with(&prefix) {
            found.push((sid, lock["pid"].as_u64().unwrap_or(0) as u32));
        }
    }
    found
}

fn find_entry(entries: &[Value], name: &str) -> Result<Value, String> {
    entries
        .iter()
        .find(|e| e["name"] == name)
        .cloned()
        .ok_or_else(|| format!("no such worktree: {name}"))
}

pub fn worktree_remove(cwd: &str, name: &str, force: bool) -> Result<(), String> {
    let entries = read_registry();
    let entry = find_entry(&entries, name)?;
    let path = entry["path"].as_str().unwrap_or("").to_string();
    let in_use = sessions_in_dir(&path);
    if !in_use.is_empty() {
        let who: Vec<String> = in_use
            .iter()
            .map(|(id, pid)| format!("{} (pid {pid})", crate::session::short_id(id)))
            .collect();
        return Err(format!("worktree \"{name}\" is in use: session {} works in it — /cd that session to another directory (or close it) first", who.join(", ")));
    }
    let st = git(&path, &["status", "--porcelain"]);
    if !force && st.ok && !st.out.is_empty() {
        return Err(format!(
            "worktree \"{name}\" has uncommitted changes (commit/merge first, or force)"
        ));
    }
    let r = git(cwd, &["worktree", "remove", "--force", &path]);
    if !r.ok && Path::new(&path).exists() {
        return Err(format!("git worktree remove: {}", r.err));
    }
    git(
        cwd,
        &["branch", "-d", entry["branch"].as_str().unwrap_or("")],
    );
    write_registry(
        &entries
            .into_iter()
            .filter(|e| e["name"] != name)
            .collect::<Vec<_>>(),
    )
}

pub fn worktree_merge(cwd: &str, name: &str) -> Result<(bool, String), String> {
    let entry = find_entry(&read_registry(), name)?;
    let ms = git(cwd, &["status", "--porcelain"]);
    if ms.ok && !ms.out.is_empty() {
        return Err(
            "main workspace has uncommitted changes — commit or stash before merging".into(),
        );
    }
    let r = git(
        cwd,
        &["merge", "--no-edit", entry["branch"].as_str().unwrap_or("")],
    );
    if !r.ok {
        let aborted = git(cwd, &["merge", "--abort"]).ok;
        let note = if aborted {
            "\n（已自动 git merge --abort，主工作区已恢复干净）"
        } else {
            ""
        };
        return Ok((
            false,
            format!("{}{note}", if r.out.is_empty() { r.err } else { r.out }),
        ));
    }
    Ok((true, r.out))
}
