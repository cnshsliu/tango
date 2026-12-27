//! Shadow restore and offline activation.
//!
//! `prepare_shadow` reconstructs a backup into `restore/<shadowId>` (or an
//! explicit directory), verifies database and object integrity, and writes a
//! `restore-report.json`. `activate_shadow` swaps a verified shadow into the
//! live root while holding the runtime lock, preserving the replaced live data
//! for manual rollback.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backup::{
    backup_dir, backup_object_path, verify_backup, BackupError, Manifest,
};
use crate::events::{Actor, NewEvent};
use crate::lifecycle::{LockError, RootLock};
use crate::objects::{cas_path, is_valid_digest, write_atomic_cas};
use crate::paths::{restrict_file_permissions, restrict_root_permissions, hex, SwarmRoot};
use crate::store::migrations::SCHEMA_VERSION_LATEST;
use crate::store::{Store, StoreError};
use crate::util::{now_ms, utc_stamp, uuid_v4};

const SHADOW_REPORT_FORMAT: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivateFault {
    AfterMovingLiveDb,
    AfterSwappingDb,
    BeforeWritingReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowReport {
    pub format_version: u32,
    pub shadow_id: String,
    pub backup_id: String,
    pub path: PathBuf,
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub created_at_ms: i64,
    pub schema_version: i64,
    #[serde(default)]
    pub database_sha256: String,
}

#[derive(Debug, Clone)]
pub struct ActivateReport {
    pub activated: bool,
    pub shadow_id: String,
    pub backup_id: String,
    pub replaced_dir: PathBuf,
    pub report_path: PathBuf,
}

#[derive(Debug)]
pub enum RestoreError {
    Io(std::io::Error),
    Backup(BackupError),
    Store(StoreError),
    NotFound(String),
    Invalid(String),
    NotVerified(Vec<String>),
    RuntimeRunning,
    InjectedFault,
    RollbackFailed(String),
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestoreError::Io(e) => write!(f, "restore io error: {e}"),
            RestoreError::Backup(e) => write!(f, "restore backup error: {e}"),
            RestoreError::Store(e) => write!(f, "restore store error: {e}"),
            RestoreError::NotFound(m) => write!(f, "restore target not found: {m}"),
            RestoreError::Invalid(m) => write!(f, "invalid restore: {m}"),
            RestoreError::NotVerified(errors) => {
                write!(f, "shadow verification failed: {}", errors.join("; "))
            }
            RestoreError::RuntimeRunning => {
                f.write_str("cannot activate restore while runtime is running")
            }
            RestoreError::InjectedFault => f.write_str("injected activation fault"),
            RestoreError::RollbackFailed(m) => write!(f, "activation rollback failed: {m}"),
        }
    }
}

impl std::error::Error for RestoreError {}

impl From<std::io::Error> for RestoreError {
    fn from(e: std::io::Error) -> Self {
        RestoreError::Io(e)
    }
}

impl From<BackupError> for RestoreError {
    fn from(e: BackupError) -> Self {
        RestoreError::Backup(e)
    }
}

impl From<StoreError> for RestoreError {
    fn from(e: StoreError) -> Self {
        RestoreError::Store(e)
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), RestoreError> {
    std::fs::create_dir_all(path)?;
    let _ = restrict_root_permissions(path);
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), RestoreError> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    let _ = restrict_file_permissions(path, 0o600);
    Ok(())
}

fn write_report_atomic(dir: &Path, report: &ShadowReport) -> Result<PathBuf, RestoreError> {
    let bytes = serde_json::to_vec_pretty(report)
        .map_err(|e| RestoreError::Invalid(format!("serialize restore report: {e}")))?;
    let report_path = dir.join("restore-report.json");
    let tmp = dir.join(format!(".restore-report-{}.tmp", uuid_v4()));
    write_private_file(&tmp, &bytes)?;
    std::fs::rename(&tmp, &report_path)?;
    crate::backup::sync_dir_for_test(dir);
    Ok(report_path)
}

fn sha256_file(path: &Path) -> Result<(String, u64), RestoreError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total += read as u64;
    }
    Ok((hex(&hasher.finalize()), total))
}

fn random_suffix() -> String {
    uuid_v4()
        .chars()
        .filter(|c| *c != '-')
        .take(8)
        .collect()
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<(), RestoreError> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(RestoreError::Invalid(format!(
            "refusing to copy symlink {}",
            src.display()
        )));
    }
    if meta.is_dir() {
        ensure_private_dir(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            ensure_private_dir(parent)?;
        }
        let _ = std::fs::copy(src, dst)?;
        let _ = restrict_file_permissions(dst, 0o600);
        Ok(())
    }
}

fn move_dir(src: &Path, dst: &Path) -> Result<(), RestoreError> {
    if !src.exists() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        ensure_private_dir(parent)?;
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_recursive(src, dst)?;
            std::fs::remove_dir_all(src)?;
            Ok(())
        }
    }
}

fn read_manifest_at(dir: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn prepare_shadow(
    root: &SwarmRoot,
    backup_id: &str,
    explicit_dir: Option<&Path>,
) -> Result<ShadowReport, RestoreError> {
    if backup_id.is_empty()
        || backup_id.contains('/')
        || backup_id.contains('\\')
        || backup_id.starts_with('.')
    {
        return Err(RestoreError::Invalid("invalid backup id".into()));
    }
    let backup_dir_path = backup_dir(root, backup_id);
    if !backup_dir_path.is_dir() {
        return Err(RestoreError::NotFound(format!(
            "backup {backup_id} does not exist"
        )));
    }
    ensure_private_dir(&root.restore_dir())?;
    let now = now_ms();
    let shadow_id = if let Some(dir) = explicit_dir {
        if dir.exists() {
            let non_empty = std::fs::read_dir(dir)?.next().is_some();
            if non_empty {
                return Err(RestoreError::Invalid(format!(
                    "explicit shadow directory {} is not empty",
                    dir.display()
                )));
            }
        }
        ensure_private_dir(dir)?;
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("shadow-{}-{}", utc_stamp(now), random_suffix()))
    } else {
        format!("{}-{}", utc_stamp(now), random_suffix())
    };
    let shadow_dir = match explicit_dir {
        Some(dir) => dir.to_path_buf(),
        None => root.restore_dir().join(&shadow_id),
    };
    if !shadow_dir.exists() {
        ensure_private_dir(&shadow_dir)?;
    }
    ensure_private_dir(&shadow_dir.join("db"))?;
    ensure_private_dir(&shadow_dir.join("objects"))?;
    ensure_private_dir(&shadow_dir.join("logs"))?;

    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let manifest = read_manifest_at(&backup_dir_path);
    let schema_version = manifest
        .as_ref()
        .map(|m| m.schema_version)
        .unwrap_or(0);
    if manifest.is_none() {
        errors.push("manifest.json missing or invalid".to_string());
    }
    if let Some(ref manifest) = manifest {
        if manifest.format_version != 1 {
            errors.push(format!(
                "unsupported manifest formatVersion {}",
                manifest.format_version
            ));
        }
        if manifest.schema_version > SCHEMA_VERSION_LATEST {
            errors.push(format!(
                "backup schema version {} is newer than supported schema version {}",
                manifest.schema_version, SCHEMA_VERSION_LATEST
            ));
        }
    }

    let verify = verify_backup(root, backup_id);
    match verify {
        Ok(report) => {
            if !report.ok {
                errors.extend(report.errors);
            }
        }
        Err(error) => errors.push(format!("backup verification error: {error}")),
    }

    // Copy database snapshot into shadow.
    let mut database_sha256 = String::new();
    let shadow_db = shadow_dir.join("db").join("swarm.db");
    if let Some(ref manifest) = manifest {
        let src_db = backup_dir_path.join(&manifest.database.path);
        match std::fs::read(&src_db) {
            Ok(bytes) => {
                let digest = hex(&Sha256::digest(&bytes));
                if digest != manifest.database.sha256
                    || bytes.len() as u64 != manifest.database.size
                {
                    errors.push("backup database failed sha256/size verification".to_string());
                } else if let Err(error) = write_private_file(&shadow_db, &bytes) {
                    errors.push(format!("write shadow database: {error}"));
                } else {
                    database_sha256 = digest;
                }
            }
            Err(error) => errors.push(format!("read backup database: {error}")),
        }
    }

    // Copy objects referenced by the manifest with verification.
    let mut manifest_digests = std::collections::HashSet::new();
    if let Some(ref manifest) = manifest {
        for object in &manifest.objects {
            manifest_digests.insert(object.digest.clone());
            if !is_valid_digest(&object.digest) {
                errors.push(format!("invalid manifest digest {}", object.digest));
                continue;
            }
            let src = backup_object_path(root, &object.digest);
            match std::fs::read(&src) {
                Ok(bytes) => {
                    let digest = hex(&Sha256::digest(&bytes));
                    if digest != object.digest || bytes.len() as u64 != object.size {
                        errors.push(format!(
                            "backup object {} failed verification",
                            object.digest
                        ));
                        continue;
                    }
                    if let Err(error) =
                        write_atomic_cas(&shadow_dir.join("objects"), &bytes)
                    {
                        errors.push(format!(
                            "copy object {} into shadow: {error}",
                            object.digest
                        ));
                    }
                }
                Err(error) => errors.push(format!(
                    "backup object {} unreadable: {error}",
                    object.digest
                )),
            }
        }
    }

    // Validate the shadow database and its object references.
    if shadow_db.exists() && database_sha256.len() == 64 {
        match Connection::open_with_flags(
            &shadow_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        ) {
            Ok(conn) => {
                match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)) {
                    Ok(result) if result == "ok" => {}
                    Ok(result) => errors.push(format!(
                        "shadow database integrity_check failed: {result}"
                    )),
                    Err(error) => errors.push(format!("shadow database check: {error}")),
                }
                let user_version: i64 = conn
                    .query_row("PRAGMA user_version", [], |r| r.get(0))
                    .unwrap_or(0);
                if user_version > SCHEMA_VERSION_LATEST {
                    errors.push(format!(
                        "shadow database schema version {user_version} is newer than supported schema version {SCHEMA_VERSION_LATEST}"
                    ));
                }
                let objects: Vec<(String, i64)> = conn
                    .prepare("SELECT digest, size FROM objects ORDER BY digest")
                    .and_then(|mut stmt| {
                        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .unwrap_or_default();
                for (digest, size) in objects {
                    if !manifest_digests.contains(&digest) {
                        errors.push(format!(
                            "shadow database references object {digest} missing from manifest"
                        ));
                    }
                    if is_valid_digest(&digest) {
                        let path = cas_path(&shadow_dir.join("objects"), &digest);
                        match sha256_file(&path) {
                            Ok((actual, actual_size)) => {
                                if actual != digest {
                                    errors.push(format!(
                                        "shadow object {digest} digest mismatch"
                                    ));
                                } else if actual_size != size.max(0) as u64 {
                                    errors.push(format!("shadow object {digest} size mismatch"));
                                }
                            }
                            Err(_) => errors.push(format!(
                                "shadow object {digest} missing or unreadable"
                            )),
                        }
                    }
                }
                validate_shadow_graph(&conn, &mut errors);
            }
            Err(error) => errors.push(format!("open shadow database: {error}")),
        }
    } else if manifest.is_some() {
        errors.push("shadow database missing".to_string());
    }

    warnings.push(
        "restore activation is offline and preserves replaced live data for manual recovery"
            .to_string(),
    );
    let report = ShadowReport {
        format_version: SHADOW_REPORT_FORMAT,
        shadow_id,
        backup_id: backup_id.to_string(),
        path: shadow_dir.clone(),
        ok: errors.is_empty(),
        errors,
        warnings,
        created_at_ms: now,
        schema_version,
        database_sha256,
    };
    write_report_atomic(&shadow_dir, &report)?;
    Ok(report)
}


fn validate_shadow_graph(conn: &Connection, errors: &mut Vec<String>) {
    let table_exists = |name: &str| -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .map(|found| found != 0)
        .unwrap_or(false)
    };
    let checks: [(&str, &[&str], &str); 7] = [
        (
            "task assignee/member swarm mismatch",
            &["tasks", "swarm_members"],
            "SELECT COUNT(*) FROM tasks t JOIN swarm_members m ON m.id=t.assignee_member_id \
             WHERE m.swarm_id != t.swarm_id",
        ),
        (
            "task lease/task/member swarm mismatch",
            &["task_leases", "tasks", "swarm_members"],
            "SELECT COUNT(*) FROM task_leases l JOIN tasks t ON t.id=l.task_id \
             JOIN swarm_members m ON m.id=l.member_id \
             WHERE l.swarm_id != t.swarm_id OR l.swarm_id != m.swarm_id",
        ),
        (
            "task references a lease that does not belong to it",
            &["tasks", "task_leases"],
            "SELECT COUNT(*) FROM tasks t WHERE t.lease_id IS NOT NULL AND NOT EXISTS (\
             SELECT 1 FROM task_leases l WHERE l.lease_id=t.lease_id AND l.task_id=t.id)",
        ),
        (
            "action ledger references a missing approval",
            &["action_ledger", "approvals"],
            "SELECT COUNT(*) FROM action_ledger l WHERE l.approval_id IS NOT NULL AND NOT EXISTS (\
             SELECT 1 FROM approvals a WHERE a.id=l.approval_id)",
        ),
        (
            "secret reference references a missing swarm",
            &["secret_refs", "swarms"],
            "SELECT COUNT(*) FROM secret_refs s WHERE s.swarm_id IS NOT NULL AND NOT EXISTS (\
             SELECT 1 FROM swarms w WHERE w.id=s.swarm_id)",
        ),
        (
            "delegation references a missing parent or child swarm",
            &["delegations", "swarms"],
            "SELECT COUNT(*) FROM delegations d WHERE NOT EXISTS (\
             SELECT 1 FROM swarms p WHERE p.id=d.parent_swarm_id) OR NOT EXISTS (\
             SELECT 1 FROM swarms c WHERE c.id=d.child_swarm_id)",
        ),
        (
            "acceptance state references a missing swarm",
            &["acceptance_states", "swarms"],
            "SELECT COUNT(*) FROM acceptance_states a WHERE NOT EXISTS (\
             SELECT 1 FROM swarms s WHERE s.id=a.swarm_id)",
        ),
    ];
    for (label, tables, sql) in checks {
        if !tables.iter().all(|table| table_exists(table)) {
            continue;
        }
        match conn.query_row(sql, [], |row| row.get::<_, i64>(0)) {
            Ok(0) => {}
            Ok(count) => errors.push(format!(
                "shadow task graph/lease/auth check failed: {label}: {count} row(s)"
            )),
            Err(error) => errors.push(format!(
                "shadow graph check query failed ({label}): {error}"
            )),
        }
    }
}

pub fn find_shadow(root: &SwarmRoot, shadow_ref: &str) -> Result<(PathBuf, ShadowReport), RestoreError> {
    if shadow_ref.is_empty() {
        return Err(RestoreError::Invalid("empty shadow reference".into()));
    }
    let candidate_path = Path::new(shadow_ref);
    let dir = if candidate_path.is_absolute()
        || shadow_ref.contains('/')
        || shadow_ref.contains('\\')
    {
        candidate_path.to_path_buf()
    } else {
        root.restore_dir().join(shadow_ref)
    };
    let report_path = dir.join("restore-report.json");
    if !report_path.is_file() {
        return Err(RestoreError::NotFound(format!(
            "shadow {shadow_ref} has no restore-report.json"
        )));
    }
    let text = std::fs::read_to_string(&report_path)?;
    let report: ShadowReport = serde_json::from_str(&text)
        .map_err(|e| RestoreError::Invalid(format!("restore report parse failed: {e}")))?;
    Ok((dir, report))
}

fn validate_shadow(root: &SwarmRoot, dir: &Path, report: &ShadowReport) -> Vec<String> {
    let mut errors = Vec::new();
    if !report.ok {
        errors.extend(report.errors.clone());
        if errors.is_empty() {
            errors.push("shadow report is not ok".to_string());
        }
    }
    let shadow_db = dir.join("db").join("swarm.db");
    match sha256_file(&shadow_db) {
        Ok((digest, _)) => {
            if !report.database_sha256.is_empty() && digest != report.database_sha256 {
                errors.push("shadow database changed since preparation".to_string());
            }
        }
        Err(error) => errors.push(format!("shadow database unreadable: {error}")),
    }
    if let Ok(conn) = Connection::open_with_flags(
        &shadow_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    ) {
        match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)) {
            Ok(result) if result == "ok" => {}
            Ok(result) => errors.push(format!("shadow database integrity_check failed: {result}")),
            Err(error) => errors.push(format!("shadow database check failed: {error}")),
        }
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if user_version > SCHEMA_VERSION_LATEST {
            errors.push(format!(
                "shadow schema version {user_version} is newer than supported {SCHEMA_VERSION_LATEST}"
            ));
        }
        let objects: Vec<(String, i64)> = conn
            .prepare("SELECT digest, size FROM objects ORDER BY digest")
            .and_then(|mut stmt| {
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        for (digest, size) in objects {
            if !is_valid_digest(&digest) {
                errors.push(format!("shadow database has invalid digest {digest}"));
                continue;
            }
            let path = cas_path(&dir.join("objects"), &digest);
            match sha256_file(&path) {
                Ok((actual, actual_size)) => {
                    if actual != digest {
                        errors.push(format!("shadow object {digest} digest mismatch"));
                    } else if actual_size != size.max(0) as u64 {
                        errors.push(format!("shadow object {digest} size mismatch"));
                    }
                }
                Err(_) => errors.push(format!("shadow object {digest} missing or unreadable")),
            }
        }
    } else {
        errors.push("shadow database cannot be opened".to_string());
    }
    let _ = root;
    errors
}

struct RollbackCtx<'a> {
    root: &'a SwarmRoot,
    shadow_dir: &'a Path,
    stage_dir: &'a Path,
    replaced_dir: &'a Path,
    failed_dir: &'a Path,
}

fn rollback(ctx: &RollbackCtx<'_>) -> Result<(), String> {
    let mut failures = Vec::new();
    ensure_private_dir(ctx.failed_dir).map_err(|e| e.to_string())?;
    // Move restored live dirs aside.
    let live_db = ctx.root.db_dir();
    let live_objects = ctx.root.objects_dir();
    if live_db.exists() {
        if let Err(error) = move_dir(&live_db, &ctx.failed_dir.join("db")) {
            failures.push(format!("move restored db aside: {error}"));
        }
    }
    if live_objects.exists() {
        if let Err(error) = move_dir(&live_objects, &ctx.failed_dir.join("objects")) {
            failures.push(format!("move restored objects aside: {error}"));
        }
    }
    for (name, live) in [
        ("db", live_db.clone()),
        ("objects", live_objects.clone()),
    ] {
        let original = ctx.replaced_dir.join(name);
        if original.exists() {
            if let Err(error) = move_dir(&original, &live) {
                failures.push(format!("restore original {name}: {error}"));
            }
        }
    }
    let meta_original = ctx.replaced_dir.join("runtime.json");
    if meta_original.exists() {
        if let Err(error) = std::fs::rename(&meta_original, ctx.root.runtime_meta()) {
            failures.push(format!("restore runtime.json: {error}"));
        }
    }
    let upgrade_original = ctx.replaced_dir.join("upgrade.json");
    if upgrade_original.exists() {
        if let Err(error) = std::fs::rename(&upgrade_original, ctx.root.upgrade_state()) {
            failures.push(format!("restore upgrade.json: {error}"));
        }
    }
    // Return staged shadow contents to the shadow directory.
    if ctx.stage_dir.join("db").exists() {
        if let Err(error) = move_dir(&ctx.stage_dir.join("db"), &ctx.shadow_dir.join("db")) {
            failures.push(format!("restore shadow db: {error}"));
        }
    }
    if ctx.stage_dir.join("objects").exists() {
        if let Err(error) =
            move_dir(&ctx.stage_dir.join("objects"), &ctx.shadow_dir.join("objects"))
        {
            failures.push(format!("restore shadow objects: {error}"));
        }
    }
    if !ctx.shadow_dir.join("db").exists() && ctx.failed_dir.join("db").exists() {
        if let Err(error) = move_dir(&ctx.failed_dir.join("db"), &ctx.shadow_dir.join("db")) {
            failures.push(format!("restore shadow db from swapped copy: {error}"));
        }
    }
    if !ctx.shadow_dir.join("objects").exists() && ctx.failed_dir.join("objects").exists() {
        if let Err(error) =
            move_dir(&ctx.failed_dir.join("objects"), &ctx.shadow_dir.join("objects"))
        {
            failures.push(format!("restore shadow objects from swapped copy: {error}"));
        }
    }
    let _ = std::fs::remove_dir_all(ctx.failed_dir);
    let _ = std::fs::remove_dir_all(ctx.stage_dir);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

pub fn activate_shadow(root: &SwarmRoot, shadow_ref: &str) -> Result<ActivateReport, RestoreError> {
    activate_inner(root, shadow_ref, None)
}

pub fn activate_shadow_with_fault(
    root: &SwarmRoot,
    shadow_ref: &str,
    fault: ActivateFault,
) -> Result<ActivateReport, RestoreError> {
    activate_inner(root, shadow_ref, Some(fault))
}

fn activate_inner(
    root: &SwarmRoot,
    shadow_ref: &str,
    fault: Option<ActivateFault>,
) -> Result<ActivateReport, RestoreError> {
    let _start_lock = match RootLock::acquire_start(root) {
        Ok(lock) => lock,
        Err(LockError::Held) => return Err(RestoreError::RuntimeRunning),
        Err(LockError::Io(error)) => return Err(RestoreError::Io(error)),
    };
    // Runtime lock is the final guard against activating under a live runtime.
    let _runtime_lock = match RootLock::acquire(root) {
        Ok(lock) => lock,
        Err(LockError::Held) => return Err(RestoreError::RuntimeRunning),
        Err(LockError::Io(error)) => return Err(RestoreError::Io(error)),
    };
    activate_verified_shadow_locked(root, shadow_ref, fault)
}

/// Activation body for callers that already hold both `start.lock` and
/// `runtime.lock` (for example upgrade rollback).
pub(crate) fn activate_verified_shadow_locked(
    root: &SwarmRoot,
    shadow_ref: &str,
    fault: Option<ActivateFault>,
) -> Result<ActivateReport, RestoreError> {
    let (shadow_dir, report) = find_shadow(root, shadow_ref)?;
    let validation_errors = validate_shadow(root, &shadow_dir, &report);
    if !validation_errors.is_empty() {
        return Err(RestoreError::NotVerified(validation_errors));
    }

    ensure_private_dir(&root.restore_dir())?;
    let now = now_ms();
    let stage_dir = root.restore_dir().join(format!(".stage-{}", uuid_v4()));
    let replaced_dir = root
        .restore_dir()
        .join(format!("replaced-{}-{}", utc_stamp(now), random_suffix()));
    let failed_dir = root.restore_dir().join(format!(".failed-{}", uuid_v4()));
    ensure_private_dir(&stage_dir)?;
    ensure_private_dir(&replaced_dir)?;

    let ctx = RollbackCtx {
        root,
        shadow_dir: &shadow_dir,
        stage_dir: &stage_dir,
        replaced_dir: &replaced_dir,
        failed_dir: &failed_dir,
    };

    let activation = (|| -> Result<(PathBuf, PathBuf), RestoreError> {
        // Stage restored contents from the shadow directory.
        move_dir(&shadow_dir.join("db"), &stage_dir.join("db"))?;
        move_dir(&shadow_dir.join("objects"), &stage_dir.join("objects"))?;
        // Move live state aside.
        move_dir(&root.db_dir(), &replaced_dir.join("db"))?;
        move_dir(&root.objects_dir(), &replaced_dir.join("objects"))?;
        if root.runtime_meta().exists() {
            let _ = std::fs::rename(root.runtime_meta(), replaced_dir.join("runtime.json"));
        }
        if root.upgrade_state().exists() {
            let _ = std::fs::rename(root.upgrade_state(), replaced_dir.join("upgrade.json"));
        }
        if fault == Some(ActivateFault::AfterMovingLiveDb) {
            return Err(RestoreError::InjectedFault);
        }
        // Swap staged contents into the live root.
        move_dir(&stage_dir.join("db"), &root.db_dir())?;
        move_dir(&stage_dir.join("objects"), &root.objects_dir())?;
        if fault == Some(ActivateFault::AfterSwappingDb) {
            return Err(RestoreError::InjectedFault);
        }

        // Migrate if needed and record the activation event.
        let mut store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST)?;
        store.migrate()?;
        if store.schema_version()? != SCHEMA_VERSION_LATEST {
            return Err(RestoreError::Invalid(
                "restored database did not reach supported schema version".into(),
            ));
        }
        store.write_tx(Actor::runtime(), now_ms(), |_| {
            Ok((
                (),
                vec![NewEvent::new(
                    "restore.activated",
                    serde_json::json!({
                        "backupId": report.backup_id,
                        "shadowId": report.shadow_id,
                    }),
                )],
            ))
        })?;
        drop(store);

        if fault == Some(ActivateFault::BeforeWritingReport) {
            return Err(RestoreError::InjectedFault);
        }
        let applied_dir = root.restore_dir().join("applied");
        ensure_private_dir(&applied_dir)?;
        let applied_path = applied_dir.join(format!("{}.json", report.shadow_id));
        let applied = serde_json::json!({
            "shadowId": report.shadow_id,
            "backupId": report.backup_id,
            "activatedAtMs": now_ms(),
            "replacedDir": replaced_dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        });
        let bytes = serde_json::to_vec_pretty(&applied)
            .map_err(|e| RestoreError::Invalid(format!("serialize activation: {e}")))?;
        write_private_file(&applied_path, &bytes)?;
        let _ = std::fs::remove_dir_all(&stage_dir);
        Ok((replaced_dir.clone(), applied_path))
    })();

    match activation {
        Ok((replaced_dir, report_path)) => Ok(ActivateReport {
            activated: true,
            shadow_id: report.shadow_id,
            backup_id: report.backup_id,
            replaced_dir,
            report_path,
        }),
        Err(error) => {
            let rollback_result = rollback(&ctx);
            match rollback_result {
                Ok(()) => Err(error),
                Err(detail) => Err(RestoreError::RollbackFailed(detail)),
            }
        }
    }
}
