//! git-snapshot.ts ported: workspace checkpoints on a TEMP git index (branch/index untouched),
//! tar.gz fallback for plain dirs with excludes/limits/pruning, and smart-delete restore.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The turn's interrupt reached a snapshot command: it was killed and the checkpoint is skipped.
pub const ABORTED: &str = "aborted";

fn interrupted(abort: Option<&Arc<AtomicBool>>) -> bool {
    abort.is_some_and(|a| a.load(Ordering::Relaxed))
}

pub const TAR_EXCLUDES: &[&str] = &[
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    "venvs",
    ".cache",
    ".npm",
    ".pnpm-store",
    ".yarn",
    ".gradle",
    ".m2",
    "miniconda3",
    "anaconda3",
    ".conda",
    "Library",
    "AppData",
];
pub const TAR_LIMIT_FILES: u64 = 20_000;
pub const TAR_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
pub const STALE_SESSION_MS: i64 = 7 * 24 * 3600_000;

fn run(
    cmd: &str,
    args: &[String],
    cwd: &str,
    env: &[(String, String)],
    timeout_ms: u64,
    abort: Option<&Arc<AtomicBool>>,
) -> (i32, String, String) {
    let mut c = Command::new(cmd);
    c.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(_) => return (-1, String::new(), String::new()),
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut o) = child.stdout.take() {
                    use std::io::Read;
                    let _ = o.read_to_string(&mut out);
                }
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.read_to_string(&mut err);
                }
                return (st.code().unwrap_or(-1), out, err);
            }
            Ok(None) => {
                // a snapshot is the turn's own work: an interrupt (Ctrl+C) stops it too
                if interrupted(abort) || std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (
                        -1,
                        String::new(),
                        if interrupted(abort) {
                            ABORTED.into()
                        } else {
                            "timeout".into()
                        },
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return (-1, String::new(), String::new()),
        }
    }
}

fn git_with(
    cwd: &str,
    args: &[&str],
    env: &[(String, String)],
    abort: Option<&Arc<AtomicBool>>,
) -> Result<String, String> {
    let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (code, out, err) = run("git", &a, cwd, env, 10_000, abort);
    if code != 0 {
        return Err(format!(
            "git {}: {}",
            args[0],
            if err.trim().is_empty() {
                out.trim()
            } else {
                err.trim()
            }
        ));
    }
    Ok(out)
}

fn git(cwd: &str, args: &[&str], env: &[(String, String)]) -> Result<String, String> {
    git_with(cwd, args, env, None)
}

fn git_ok(cwd: &str, args: &[&str], env: &[(String, String)]) -> Option<String> {
    git(cwd, args, env).ok()
}

fn repo_root(cwd: &str, abort: Option<&Arc<AtomicBool>>) -> Option<String> {
    git_with(cwd, &["rev-parse", "--show-toplevel"], &[], abort)
        .ok()
        .map(|s| s.trim().to_string())
}

fn snapshots_dir() -> PathBuf {
    crate::paths::tango_dir().join("snapshots")
}

/// Every file under root (relative, posix), skipping .git and node_modules.
pub fn list_files(root: &str) -> Vec<String> {
    let mut out = Vec::new();
    walk_files(Path::new(root), Path::new(root), &mut out);
    out
}

fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if name == ".git" || name == "node_modules" {
                continue;
            }
            walk_files(root, &p, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct SnapshotSession {
    pub id: String,
    pub bytes: u64,
    pub files: u64,
    pub mtime_ms: i64,
}

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Every session dir under the snapshots dir, biggest first.
pub fn snapshot_inventory(base: &Path) -> Vec<SnapshotSession> {
    let Ok(rd) = std::fs::read_dir(base) else {
        return vec![];
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        if !e.path().is_dir() {
            continue;
        }
        let id = e.file_name().to_string_lossy().into_owned();
        let Ok(files) = std::fs::read_dir(e.path()) else {
            continue;
        };
        let mut bytes = 0u64;
        let mut mtime = 0i64;
        let mut count = 0u64;
        for f in files.flatten() {
            count += 1;
            if let Ok(st) = std::fs::metadata(f.path()) {
                bytes += st.len();
                let m = mtime_ms(&f.path());
                if m > mtime {
                    mtime = m;
                }
            }
        }
        out.push(SnapshotSession {
            id,
            bytes,
            files: count,
            mtime_ms: mtime,
        });
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    out
}

pub fn session_json(s: &SnapshotSession) -> Value {
    json!({"id": s.id, "bytes": s.bytes, "files": s.files, "mtimeMs": s.mtime_ms})
}

/// Remove idle/all/named session dirs; `keep` survives unless named.
pub fn prune_snapshots(
    base: &Path,
    min_idle_ms: Option<i64>,
    all: bool,
    session: Option<&str>,
    keep: Option<&str>,
    now_ms: i64,
) -> Result<Value, String> {
    let mut candidates = snapshot_inventory(base);
    if let Some(p) = session {
        if !p.is_empty() {
            let hits: Vec<SnapshotSession> = candidates
                .iter()
                .filter(|s| {
                    s.id.starts_with(p) || (!p.contains('-') && s.id.ends_with(&format!("-{p}")))
                })
                .cloned()
                .collect();
            if hits.is_empty() {
                return Err(format!(
                    "no snapshot session matches \"{p}\" (/snapshot lists them)"
                ));
            }
            if hits.len() > 1 {
                let mut ids: Vec<String> = hits
                    .iter()
                    .map(|s| crate::session::short_id(&s.id))
                    .collect();
                ids.sort();
                return Err(format!("ambiguous \"{p}\": {}", ids.join(", ")));
            }
            candidates = hits;
        }
    }
    let idle = min_idle_ms.unwrap_or(STALE_SESSION_MS);
    let mut removed: Vec<Value> = Vec::new();
    let mut freed = 0u64;
    let mut kept: Vec<Value> = Vec::new();
    for s in candidates {
        let is_current = keep.map(|k| k == s.id).unwrap_or(false);
        let take = if session.map(|x| !x.is_empty()).unwrap_or(false) {
            true
        } else if is_current {
            false
        } else if all {
            true
        } else {
            now_ms - s.mtime_ms >= idle
        };
        if !take {
            kept.push(json!({"id": s.id, "bytes": s.bytes, "reason": if is_current { "current" } else { "recent" }}));
            continue;
        }
        let _ = std::fs::remove_dir_all(base.join(&s.id));
        freed += s.bytes;
        removed.push(session_json(&s));
    }
    Ok(json!({"removed": removed, "freedBytes": freed, "kept": kept}))
}

/// "922M", "1.1G" — bytes at the precision a size line needs.
pub fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n}B");
    }
    if n < 1024 * 1024 {
        return format!("{}K", (n as f64 / 1024.0).round() as u64);
    }
    if n < 1024 * 1024 * 1024 {
        return format!("{}M", (n as f64 / (1024.0 * 1024.0)).round() as u64);
    }
    format!("{:.1}G", n as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn measure_tree(root: &Path, limit_files: u64, limit_bytes: u64) -> (u64, u64) {
    let mut files = 0u64;
    let mut bytes = 0u64;
    walk_measure(root, limit_files, limit_bytes, &mut files, &mut bytes);
    (files, bytes)
}

fn walk_measure(dir: &Path, lf: u64, lb: u64, files: &mut u64, bytes: &mut u64) {
    if *files > lf || *bytes > lb {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if !TAR_EXCLUDES.contains(&name.as_str()) {
                walk_measure(&p, lf, lb, files, bytes);
            }
        } else if p.is_file() {
            *files += 1;
            if let Ok(st) = std::fs::metadata(&p) {
                *bytes += st.len();
            }
        }
    }
}

fn tmp_dir(prefix: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "{prefix}{}-{}",
        std::process::id(),
        mtime_ms(Path::new(".")).max(0) + rand_n()
    ));
    let _ = std::fs::create_dir_all(&p);
    p
}

fn rand_n() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as i64)
        .unwrap_or(0)
}

/// Snapshot cwd: a commit hash (git) or "tar:<path>" (plain dir); None when skipped/failed.
pub fn take_snapshot(
    cwd: &str,
    session_id: &str,
    limit_files: u64,
    limit_bytes: u64,
    abort: Option<&Arc<AtomicBool>>,
) -> Option<String> {
    if interrupted(abort) {
        return None;
    }
    if let Some(root) = repo_root(cwd, abort) {
        let tmp = tmp_dir("tango-idx-");
        let env = vec![(
            "GIT_INDEX_FILE".to_string(),
            tmp.join("index").to_string_lossy().into_owned(),
        )];
        let result = (|| -> Option<String> {
            git_with(&root, &["add", "-A", "--"], &env, abort).ok()?;
            let tree = git_with(&root, &["write-tree"], &env, abort)
                .ok()?
                .trim()
                .to_string();
            let refname = format!("refs/tango/checkpoints/{session_id}");
            let prev = git_with(&root, &["rev-parse", "--verify", &refname], &[], abort).ok();
            if interrupted(abort) {
                return None;
            }
            let hash = match prev {
                Some(p) => git(
                    &root,
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        p.trim(),
                        "-m",
                        "tango checkpoint",
                    ],
                    &env,
                )
                .ok()?
                .trim()
                .to_string(),
                None => git(
                    &root,
                    &["commit-tree", &tree, "-m", "tango checkpoint"],
                    &env,
                )
                .ok()?
                .trim()
                .to_string(),
            };
            git_with(&root, &["update-ref", &refname, &hash], &env, abort).ok()?;
            Some(hash)
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        return result;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    if std::fs::canonicalize(cwd).ok() == std::fs::canonicalize(&home).ok() {
        return None;
    }
    if interrupted(abort) {
        return None;
    }
    let (files, bytes) = measure_tree(Path::new(cwd), limit_files, limit_bytes);
    if files > limit_files || bytes > limit_bytes {
        return None;
    }
    let base = snapshots_dir();
    let _ = prune_snapshots(&base, None, false, None, Some(session_id), now_ms());
    let dir = base.join(session_id);
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let path = dir.join(format!("{}-{}.tar.gz", now_ms(), rand_n()));
    let mut args: Vec<String> = vec!["-czf".into(), path.to_string_lossy().into_owned()];
    for x in TAR_EXCLUDES {
        args.push(format!("--exclude={x}"));
    }
    let ignore = Path::new(cwd).join(".gitignore");
    if let Ok(text) = std::fs::read_to_string(&ignore) {
        for line in text.split('\n') {
            let pat = line.trim().trim_end_matches('/');
            if !pat.is_empty() && !pat.starts_with('#') && !pat.starts_with('!') {
                args.push(format!("--exclude={pat}"));
            }
        }
    }
    args.push("-C".into());
    args.push(cwd.into());
    args.push(".".into());
    let (code, _, _) = run("tar", &args, cwd, &[], 60_000, abort);
    if code != 0 {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    // keep the newest 50 snapshots per session
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut tars: Vec<(String, i64)> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|f| f.ends_with(".tar.gz"))
            .map(|f| {
                let m = mtime_ms(&dir.join(&f));
                (f, m)
            })
            .collect();
        tars.sort_by(|a, b| b.1.cmp(&a.1));
        for (f, _) in tars.into_iter().skip(50) {
            let _ = std::fs::remove_file(dir.join(f));
        }
    }
    Some(format!("tar:{}", path.to_string_lossy()))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Files inside a snapshot, workspace-relative posix paths.
pub fn snapshot_file_list(cwd: &str, snap: &str) -> Vec<String> {
    if let Some(p) = snap.strip_prefix("tar:") {
        let (code, out, _) = run("tar", &["-tzf".into(), p.into()], cwd, &[], 10_000, None);
        if code != 0 {
            return vec![];
        }
        let mut v: Vec<String> = out
            .split('\n')
            .map(|l| l.trim().trim_start_matches("./").to_string())
            .filter(|l| !l.is_empty() && !l.ends_with('/'))
            .collect();
        v.sort();
        v.dedup();
        return v;
    }
    let root = repo_root(cwd, None).unwrap_or_else(|| cwd.to_string());
    let out = git(&root, &["ls-tree", "-r", "--name-only", snap], &[]).unwrap_or_default();
    let mut v: Vec<String> = out
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Restore with smart-delete: target files back, later-only files removed (unless protected),
/// unknown files kept, user edits about to be clobbered reported.
pub fn restore_snapshot(
    cwd: &str,
    target: &str,
    later: &[String],
    protect: &[String],
) -> Result<Value, String> {
    let root = repo_root(cwd, None).unwrap_or_else(|| cwd.to_string());
    let mut overwritten: Vec<String> = Vec::new();
    let target_files = snapshot_file_list(cwd, target);
    let mut later_files: Vec<String> = Vec::new();
    for h in later {
        for f in snapshot_file_list(cwd, h) {
            if !later_files.contains(&f) {
                later_files.push(f);
            }
        }
    }
    if let Some(p) = target.strip_prefix("tar:") {
        let tmp = tmp_dir("tango-restore-");
        let (code, _, err) = run(
            "tar",
            &[
                "-xzf".into(),
                p.into(),
                "-C".into(),
                tmp.to_string_lossy().into_owned(),
            ],
            cwd,
            &[],
            60_000,
            None,
        );
        if code != 0 {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("tar extract failed: {}", err.trim()));
        }
        for f in &target_files {
            let src = tmp.join(f);
            if !src.exists() {
                continue;
            }
            let dest = Path::new(&root).join(f);
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let (c, _, e) = run(
                "cp",
                &[
                    "-p".into(),
                    src.to_string_lossy().into_owned(),
                    dest.to_string_lossy().into_owned(),
                ],
                cwd,
                &[],
                10_000,
                None,
            );
            if c != 0 {
                let _ = std::fs::remove_dir_all(&tmp);
                return Err(format!("cp failed for {f}: {}", e.trim()));
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    } else {
        let tmp = tmp_dir("tango-idx-");
        let env = vec![(
            "GIT_INDEX_FILE".to_string(),
            tmp.join("index").to_string_lossy().into_owned(),
        )];
        let r = (|| -> Result<(), String> {
            git(&root, &["read-tree", target], &env)?;
            let diff = git_ok(&root, &["diff", "--name-only", "--"], &env).unwrap_or_default();
            overwritten = diff
                .split('\n')
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            git(&root, &["checkout-index", "-a", "-f", "--"], &env)?;
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        r?;
    }
    let mut deleted: Vec<String> = Vec::new();
    for f in &later_files {
        if target_files.contains(f) || protect.contains(f) {
            continue;
        }
        let abs = Path::new(&root).join(f);
        if !abs.exists() {
            continue;
        }
        let _ = std::fs::remove_file(&abs);
        deleted.push(f.clone());
    }
    let mut kept: Vec<String> = Vec::new();
    for rel in list_files(&root) {
        if !target_files.contains(&rel) && !later_files.contains(&rel) {
            kept.push(rel);
        }
        if kept.len() >= 200 {
            break;
        }
    }
    let mut submodules = 0u64;
    if !target.starts_with("tar:") {
        let full = git_ok(&root, &["ls-tree", "-r", target], &[]).unwrap_or_default();
        for line in full.split('\n') {
            if line.starts_with("160000") {
                submodules += 1;
            }
        }
    }
    Ok(
        json!({"restored": target_files.len(), "deleted": deleted, "kept": kept, "overwritten": overwritten, "submodules": submodules}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bytes_precision() {
        assert_eq!(fmt_bytes(999), "999B");
        assert_eq!(fmt_bytes(1536), "2K");
        assert_eq!(fmt_bytes(966367641), "922M");
        assert_eq!(fmt_bytes(1181116006), "1.1G");
    }
}
