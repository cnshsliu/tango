//! Verified online backups, retention pruning, and backup object dedup.
//!
//! A backup directory contains `manifest.json` plus a consistent SQLite
//! snapshot (`database.sqlite`). Objects referenced by the snapshot are copied
//! into the shared `backups/objects/sha256/...` CAS with verification, so
//! repeated backups share unchanged objects.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::objects::{cas_path, is_valid_digest, sha256_hex, write_atomic_cas, ObjectError};
use crate::paths::{restrict_file_permissions, restrict_root_permissions, hex, SwarmRoot};
use crate::protocol::PROTOCOL_VERSION;
use crate::store::StoreError;
use crate::util::{now_ms, utc_stamp, uuid_v4};

const MANIFEST_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupKind {
    Auto,
    Manual,
    BeforeMigration,
    BeforeUpgrade,
}

impl BackupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackupKind::Auto => "auto",
            BackupKind::Manual => "manual",
            BackupKind::BeforeMigration => "beforeMigration",
            BackupKind::BeforeUpgrade => "beforeUpgrade",
        }
    }

    fn priority(self) -> u8 {
        match self {
            BackupKind::BeforeUpgrade => 3,
            BackupKind::BeforeMigration => 2,
            BackupKind::Manual => 1,
            BackupKind::Auto => 0,
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(BackupKind::Auto),
            "manual" => Some(BackupKind::Manual),
            "beforeMigration" => Some(BackupKind::BeforeMigration),
            "beforeUpgrade" => Some(BackupKind::BeforeUpgrade),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupState {
    Complete,
    Incomplete,
    Invalid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub id: String,
    pub created_at_ms: i64,
    pub kind: BackupKind,
    pub state: BackupState,
    pub verified_at_ms: Option<i64>,
    pub manifest_digest: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    pub ok: bool,
    pub errors: Vec<String>,
    pub checked_objects: usize,
    pub database_ok: bool,
}

#[derive(Debug, Clone)]
pub struct PruneReport {
    pub deleted_backups: Vec<String>,
    pub deleted_objects: usize,
    pub kept: Vec<String>,
}

#[derive(Debug)]
pub enum BackupError {
    Io(std::io::Error),
    Store(StoreError),
    Sqlite(rusqlite::Error),
    Invalid(String),
    Corrupt(String),
    NotFound(String),
    Cancelled,
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Io(e) => write!(f, "backup io error: {e}"),
            BackupError::Store(e) => write!(f, "backup store error: {e}"),
            BackupError::Sqlite(e) => write!(f, "backup sqlite error: {e}"),
            BackupError::Invalid(m) => write!(f, "invalid backup: {m}"),
            BackupError::Corrupt(m) => write!(f, "corrupt backup: {m}"),
            BackupError::NotFound(m) => write!(f, "backup not found: {m}"),
            BackupError::Cancelled => write!(f, "backup cancelled"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        BackupError::Io(e)
    }
}

impl From<StoreError> for BackupError {
    fn from(e: StoreError) -> Self {
        BackupError::Store(e)
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(e: rusqlite::Error) -> Self {
        BackupError::Sqlite(e)
    }
}

impl From<ObjectError> for BackupError {
    fn from(e: ObjectError) -> Self {
        match e {
            ObjectError::Io(err) => BackupError::Io(err),
            ObjectError::Store(err) => BackupError::Store(err),
            ObjectError::Invalid(m) => BackupError::Invalid(m),
            ObjectError::Corrupt(m) => BackupError::Corrupt(m),
            ObjectError::NotFound(m) => BackupError::NotFound(m),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectEntry {
    pub digest: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitRefEntry {
    pub repo: String,
    pub name: String,
    pub commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format_version: u32,
    pub backup_id: String,
    pub kind: BackupKind,
    pub created_at_ms: i64,
    pub runtime_version: String,
    pub schema_version: i64,
    pub protocol_version: u32,
    pub database: DatabaseEntry,
    pub objects: Vec<ObjectEntry>,
    pub object_store: String,
    /// Git refs/commits referenced by Swarms and deliverables at backup time.
    /// Empty for legacy manifests without Git metadata.
    #[serde(default)]
    pub git_refs: Vec<GitRefEntry>,
}

fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn collect_git_refs(snapshot: &Connection) -> Result<Vec<GitRefEntry>, BackupError> {
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |repo: &str, name: &str, commit: &str| {
        if commit.is_empty() {
            return;
        }
        let key = (repo.to_string(), name.to_string(), commit.to_string());
        if seen.insert(key.clone()) {
            entries.push(GitRefEntry {
                repo: key.0,
                name: key.1,
                commit: key.2,
            });
        }
    };
    let mut stmt = snapshot.prepare(
        "SELECT DISTINCT project_root, COALESCE(base_ref,''), COALESCE(integration_branch,'') \
         FROM swarms WHERE project_root IS NOT NULL AND project_root != ''",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (repo, base_ref, integration_branch) = row?;
        let repo_path = Path::new(&repo);
        if !repo_path.exists() {
            continue;
        }
        for ref_name in [base_ref, integration_branch] {
            if ref_name.is_empty() {
                continue;
            }
            let spec = format!("{ref_name}^{{commit}}");
            if let Some(commit) = git_output(repo_path, &["rev-parse", "--verify", &spec]) {
                add(&repo, &ref_name, &commit);
            }
        }
        if let Some(refs) = git_output(
            repo_path,
            &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/swarm"],
        ) {
            for line in refs.lines() {
                if let Some((name, commit)) = line.split_once(' ') {
                    add(&repo, name, commit);
                }
            }
        }
    }
    let mut stmt = snapshot.prepare(
        "SELECT DISTINCT s.project_root, d.ref_uri FROM deliverables d \
         JOIN swarms s ON s.id = d.swarm_id \
         WHERE s.project_root IS NOT NULL AND s.project_root != '' \
           AND d.ref_uri LIKE 'git:%'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (repo, ref_uri) = row?;
        let commit = ref_uri.trim_start_matches("git:").trim();
        if commit.len() >= 7 && commit.len() <= 64 && commit.chars().all(|c| c.is_ascii_hexdigit()) {
            add(&repo, &format!("deliverable:{commit}"), commit);
        }
    }
    entries.sort_by(|a, b| {
        (&a.repo, &a.name, &a.commit).cmp(&(&b.repo, &b.name, &b.commit))
    });
    Ok(entries)
}

fn git_commit_exists(repo: &str, commit: &str) -> bool {
    if commit.is_empty() || !Path::new(repo).exists() {
        return false;
    }
    let spec = format!("{commit}^{{commit}}");
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &spec])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifiedSidecar {
    verified_at_ms: i64,
    manifest_sha256: String,
}

pub fn backup_dir(root: &SwarmRoot, id: &str) -> PathBuf {
    root.backups_dir().join(id)
}

pub fn manifest_path(root: &SwarmRoot, id: &str) -> PathBuf {
    backup_dir(root, id).join("manifest.json")
}

pub fn backup_object_path(root: &SwarmRoot, digest: &str) -> PathBuf {
    cas_path(&root.backups_dir().join("objects"), digest)
}

fn ensure_private_dir(path: &Path) -> Result<(), BackupError> {
    std::fs::create_dir_all(path)?;
    let _ = restrict_root_permissions(path);
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), BackupError> {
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

fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(path) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn sync_dir_for_test(path: &Path) {
    sync_dir(path);
}

fn sha256_file(path: &Path) -> Result<(String, u64), BackupError> {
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
    let uuid = uuid_v4();
    uuid.chars().filter(|c| *c != '-').take(8).collect()
}

fn new_backup_id(now: i64) -> String {
    format!("{}-{}", utc_stamp(now), random_suffix())
}

fn create_backup_inner(
    root: &SwarmRoot,
    kind: BackupKind,
    now_ms: i64,
    runtime_version: &str,
    schema_version: i64,
    cancelled: &dyn Fn() -> bool,
) -> Result<BackupSummary, BackupError> {
    if cancelled() {
        return Err(BackupError::Cancelled);
    }
    ensure_private_dir(&root.backups_dir())?;
    ensure_private_dir(&root.backups_dir().join("objects"))?;

    let db_path = root.db_path();
    if !db_path.exists() {
        return Err(BackupError::NotFound("live database does not exist".into()));
    }

    let backup_id = new_backup_id(now_ms);
    let tmp_dir = root.backups_dir().join(format!(".tmp-{backup_id}"));
    let final_dir = backup_dir(root, &backup_id);
    let result = (|| -> Result<BackupSummary, BackupError> {
        if tmp_dir.exists() {
            std::fs::remove_dir_all(&tmp_dir)?;
        }
        ensure_private_dir(&tmp_dir)?;

        // 1. Online SQLite snapshot into tmp/database.sqlite.
        let snapshot_path = tmp_dir.join("database.sqlite");
        {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let source = Connection::open_with_flags(&db_path, flags)?;
            source.busy_timeout(Duration::from_millis(5000))?;
            let mut dest = Connection::open(&snapshot_path)?;
            let backup = rusqlite::backup::Backup::new(&source, &mut dest)?;
            loop {
                if cancelled() {
                    drop(backup);
                    return Err(BackupError::Cancelled);
                }
                use rusqlite::backup::StepResult;
                match backup.step(256)? {
                    StepResult::Done => break,
                    StepResult::More => {}
                    StepResult::Busy | StepResult::Locked => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    _ => {}
                }
            }
            drop(backup);
            dest.execute_batch("PRAGMA journal_mode=DELETE;")?;
            let check: String = dest.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            if check != "ok" {
                return Err(BackupError::Corrupt(format!(
                    "snapshot integrity_check failed: {check}"
                )));
            }
        }
        if cancelled() {
            return Err(BackupError::Cancelled);
        }

        // 2. Collect objects referenced by the snapshot database.
        let (snapshot_objects, snapshot_git_refs): (Vec<ObjectEntry>, Vec<GitRefEntry>) = {
            let snap = Connection::open_with_flags(
                &snapshot_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
            )?;
            let mut stmt = snap.prepare("SELECT digest, size FROM objects ORDER BY digest")?;
            let rows = stmt.query_map([], |row| {
                Ok(ObjectEntry {
                    digest: row.get::<_, String>(0)?,
                    size: row.get::<_, i64>(1)? as u64,
                })
            })?;
            let objects = rows.collect::<Result<Vec<_>, _>>()?;
            let git_refs = collect_git_refs(&snap)?;
            (objects, git_refs)
        };

        let shared_objects = root.backups_dir().join("objects");
        for entry in &snapshot_objects {
            if cancelled() {
                return Err(BackupError::Cancelled);
            }
            if !is_valid_digest(&entry.digest) {
                return Err(BackupError::Corrupt(format!(
                    "invalid object digest {}",
                    entry.digest
                )));
            }
            let live_path = root
                .objects_dir()
                .join("sha256")
                .join(&entry.digest[..2])
                .join(&entry.digest);
            let bytes = std::fs::read(&live_path).map_err(|e| {
                BackupError::Corrupt(format!(
                    "object {} unreadable: {e}",
                    entry.digest
                ))
            })?;
            let actual = sha256_hex(&bytes);
            if actual != entry.digest || bytes.len() as u64 != entry.size {
                return Err(BackupError::Corrupt(format!(
                    "object {} failed verification",
                    entry.digest
                )));
            }
            let (stored_digest, _) = write_atomic_cas(&shared_objects, &bytes)?;
            if stored_digest != entry.digest {
                return Err(BackupError::Corrupt(format!(
                    "backup object digest mismatch for {}",
                    entry.digest
                )));
            }
        }
        if cancelled() {
            return Err(BackupError::Cancelled);
        }

        // 3. Hash the snapshot and write the manifest last.
        let (database_sha256, database_size) = sha256_file(&snapshot_path)?;
        if let Some(parent) = snapshot_path.parent() {
            sync_dir(parent);
        }
        let manifest = Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            backup_id: backup_id.clone(),
            kind,
            created_at_ms: now_ms,
            runtime_version: runtime_version.to_string(),
            schema_version,
            protocol_version: PROTOCOL_VERSION,
            database: DatabaseEntry {
                path: "database.sqlite".to_string(),
                size: database_size,
                sha256: database_sha256,
            },
            objects: snapshot_objects,
            object_store: "shared".to_string(),
            git_refs: snapshot_git_refs,
        };
        let manifest_json = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| BackupError::Invalid(format!("serialize manifest: {e}")))?;
        write_private_file(&tmp_dir.join("manifest.json"), &manifest_json)?;
        sync_dir(&tmp_dir);
        std::fs::rename(&tmp_dir, &final_dir)?;
        sync_dir(&root.backups_dir());
        // Mark newly created backup verified (its own creation verified every
        // file it just wrote).
        let sidecar = VerifiedSidecar {
            verified_at_ms: now_ms,
            manifest_sha256: sha256_hex(&manifest_json),
        };
        let sidecar_bytes = serde_json::to_vec_pretty(&sidecar)
            .map_err(|e| BackupError::Invalid(format!("serialize verified sidecar: {e}")))?;
        let _ = write_private_file(&final_dir.join("verified.json"), &sidecar_bytes);

        let summary = BackupSummary {
            id: backup_id.clone(),
            created_at_ms: now_ms,
            kind,
            state: BackupState::Complete,
            verified_at_ms: Some(now_ms),
            manifest_digest: Some(sidecar.manifest_sha256),
        };
        Ok(summary)
    })();

    match result {
        Ok(summary) => Ok(summary),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            Err(error)
        }
    }
}

pub fn create_backup(
    root: &SwarmRoot,
    kind: BackupKind,
    now_ms: i64,
    runtime_version: &str,
    schema_version: i64,
) -> Result<BackupSummary, BackupError> {
    create_backup_with_cancel(
        root,
        kind,
        now_ms,
        runtime_version,
        schema_version,
        &|| false,
    )
}

pub fn create_backup_with_cancel(
    root: &SwarmRoot,
    kind: BackupKind,
    now_ms: i64,
    runtime_version: &str,
    schema_version: i64,
    cancelled: &dyn Fn() -> bool,
) -> Result<BackupSummary, BackupError> {
    create_backup_inner(
        root,
        kind,
        now_ms,
        runtime_version,
        schema_version,
        cancelled,
    )
}

fn read_manifest(dir: &Path) -> Result<Manifest, BackupError> {
    let text = std::fs::read_to_string(dir.join("manifest.json"))?;
    serde_json::from_str(&text)
        .map_err(|e| BackupError::Invalid(format!("manifest parse failed: {e}")))
}

fn read_verified_sidecar(dir: &Path) -> Option<VerifiedSidecar> {
    let text = std::fs::read_to_string(dir.join("verified.json")).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn list_backups(root: &SwarmRoot) -> Result<Vec<BackupSummary>, BackupError> {
    let backups_dir = root.backups_dir();
    let entries = match std::fs::read_dir(&backups_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(BackupError::Io(e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "objects" || name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        match read_manifest(&dir) {
            Ok(manifest) if manifest.backup_id == name => {
                let sidecar = read_verified_sidecar(&dir);
                out.push(BackupSummary {
                    id: manifest.backup_id,
                    created_at_ms: manifest.created_at_ms,
                    kind: manifest.kind,
                    state: BackupState::Complete,
                    verified_at_ms: sidecar.as_ref().map(|s| s.verified_at_ms),
                    manifest_digest: sidecar.as_ref().map(|s| s.manifest_sha256.clone()),
                });
            }
            Ok(_) | Err(_) => {
                let created_at_ms = metadata_mtime_ms(&dir);
                out.push(BackupSummary {
                    id: name,
                    created_at_ms,
                    kind: BackupKind::Manual,
                    state: BackupState::Invalid,
                    verified_at_ms: None,
                    manifest_digest: None,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

fn metadata_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn verify_backup(root: &SwarmRoot, backup_id: &str) -> Result<VerifyReport, BackupError> {
    verify_backup_inner(root, backup_id, true)
}

/// Read-only verification (does not update `verified.json`), used by `doctor`
/// and CLI verify commands that must not mutate backup directories.
pub fn verify_backup_readonly(
    root: &SwarmRoot,
    backup_id: &str,
) -> Result<VerifyReport, BackupError> {
    verify_backup_inner(root, backup_id, false)
}

fn verify_backup_inner(
    root: &SwarmRoot,
    backup_id: &str,
    update_sidecar: bool,
) -> Result<VerifyReport, BackupError> {
    if backup_id.contains('/') || backup_id.contains('\\') || backup_id.starts_with('.') {
        return Err(BackupError::Invalid("invalid backup id".into()));
    }
    let dir = backup_dir(root, backup_id);
    if !dir.is_dir() {
        return Err(BackupError::NotFound(backup_id.to_string()));
    }
    let manifest = match read_manifest(&dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            return Ok(VerifyReport {
                ok: false,
                errors: vec![format!("manifest invalid: {error}")],
                checked_objects: 0,
                database_ok: false,
            })
        }
    };
    let mut errors = Vec::new();
    if manifest.format_version != MANIFEST_FORMAT_VERSION {
        errors.push(format!(
            "unsupported manifest formatVersion {}",
            manifest.format_version
        ));
    }
    if manifest.backup_id != backup_id {
        errors.push(format!(
            "manifest backupId {} does not match directory {backup_id}",
            manifest.backup_id
        ));
    }
    let db_path = dir.join(&manifest.database.path);
    let mut database_ok = false;
    match sha256_file(&db_path) {
        Ok((digest, size)) => {
            if digest != manifest.database.sha256 {
                errors.push(format!(
                    "database sha256 mismatch: expected {}, got {digest}",
                    manifest.database.sha256
                ));
            } else if size != manifest.database.size {
                errors.push(format!(
                    "database size mismatch: expected {}, got {size}",
                    manifest.database.size
                ));
            } else {
                match Connection::open_with_flags(
                    &db_path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
                ) {
                    Ok(conn) => {
                        match conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                        {
                            Ok(result) if result == "ok" => database_ok = true,
                            Ok(result) => errors.push(format!(
                                "database integrity_check failed: {result}"
                            )),
                            Err(e) => errors.push(format!("database integrity_check error: {e}")),
                        }
                    }
                    Err(e) => errors.push(format!("database cannot be opened: {e}")),
                }
            }
        }
        Err(e) => errors.push(format!("database unreadable: {e}")),
    }

    let mut checked_objects = 0usize;
    let mut manifest_digests = std::collections::HashSet::new();
    for object in &manifest.objects {
        checked_objects += 1;
        manifest_digests.insert(object.digest.clone());
        if !is_valid_digest(&object.digest) {
            errors.push(format!("invalid digest {}", object.digest));
            continue;
        }
        let path = backup_object_path(root, &object.digest);
        match sha256_file(&path) {
            Ok((digest, size)) => {
                if digest != object.digest {
                    errors.push(format!("object {} digest mismatch", object.digest));
                } else if size != object.size {
                    errors.push(format!("object {} size mismatch", object.digest));
                }
            }
            Err(_) => errors.push(format!("object {} missing or unreadable", object.digest)),
        }
    }

    for git_ref in &manifest.git_refs {
        if !git_commit_exists(&git_ref.repo, &git_ref.commit) {
            errors.push(format!(
                "git commit {} ({}) missing or unreadable in {}",
                git_ref.commit, git_ref.name, git_ref.repo
            ));
        }
    }

    if database_ok {
        if let Ok(conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        ) {
            let referenced: Vec<String> = conn
                .prepare("SELECT DISTINCT digest FROM object_refs ORDER BY digest")
                .and_then(|mut stmt| {
                    stmt.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()
                })
                .unwrap_or_default();
            for digest in referenced {
                if !manifest_digests.contains(&digest) {
                    errors.push(format!(
                        "database references object {digest} missing from manifest"
                    ));
                }
            }
        }
    }

    let ok = errors.is_empty() && database_ok;
    if ok && update_sidecar {
        let manifest_sha = sha256_file(&dir.join("manifest.json"))
            .map(|(digest, _)| digest)
            .unwrap_or_default();
        let sidecar = VerifiedSidecar {
            verified_at_ms: now_ms(),
            manifest_sha256: manifest_sha,
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&sidecar) {
            let _ = write_private_file(&dir.join("verified.json"), &bytes);
        }
    }
    Ok(VerifyReport {
        ok,
        errors,
        checked_objects,
        database_ok,
    })
}

/// Sort order for retention: newest first; at equal timestamps, pre-upgrade /
/// pre-migration backups outrank manual, which outranks automatic backups.
pub fn retention_order(manifests: &[(String, i64, BackupKind)]) -> Vec<String> {
    let mut sorted: Vec<&(String, i64, BackupKind)> = manifests.iter().collect();
    sorted.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.priority().cmp(&a.2.priority()))
            .then_with(|| b.0.cmp(&a.0))
    });
    sorted.into_iter().map(|(id, _, _)| id.clone()).collect()
}

pub fn prune_backups(
    root: &SwarmRoot,
    keep: usize,
    _now_ms: i64,
) -> Result<PruneReport, BackupError> {
    let keep = keep.max(1);
    let backups_dir = root.backups_dir();
    let entries = match std::fs::read_dir(&backups_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PruneReport {
                deleted_backups: Vec::new(),
                deleted_objects: 0,
                kept: Vec::new(),
            })
        }
        Err(e) => return Err(BackupError::Io(e)),
    };
    struct Candidate {
        id: String,
        created_at_ms: i64,
        kind: BackupKind,
        verified: bool,
        objects: Vec<String>,
    }
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "objects" || name.starts_with('.') {
            continue;
        }
        // Invalid/incomplete directories are preserved for forensics and never
        // counted as candidates for deletion.
        let manifest = match read_manifest(&entry.path()) {
            Ok(manifest) if manifest.backup_id == name => manifest,
            _ => continue,
        };
        let verified = read_verified_sidecar(&entry.path()).is_some();
        candidates.push(Candidate {
            id: name,
            created_at_ms: manifest.created_at_ms,
            kind: manifest.kind,
            verified,
            objects: manifest.objects.into_iter().map(|o| o.digest).collect(),
        });
    }
    let ordering_input: Vec<(String, i64, BackupKind)> = candidates
        .iter()
        .map(|c| (c.id.clone(), c.created_at_ms, c.kind))
        .collect();
    let ordered_ids = retention_order(&ordering_input);
    let mut kept_ids: Vec<String> = ordered_ids.iter().take(keep).cloned().collect();
    // Never delete the last verified backup even if its timestamp is older.
    if !kept_ids.iter().any(|id| {
        candidates
            .iter()
            .find(|c| &c.id == id)
            .map(|c| c.verified)
            .unwrap_or(false)
    }) {
        if let Some(newest_verified) = candidates
            .iter()
            .filter(|c| c.verified)
            .max_by(|a, b| {
                a.created_at_ms
                    .cmp(&b.created_at_ms)
                    .then_with(|| a.kind.priority().cmp(&b.kind.priority()))
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|c| c.id.clone())
        {
            if let Some(last) = kept_ids.pop() {
                let _ = last;
            }
            kept_ids.push(newest_verified);
        }
    }
    let mut deleted_backups = Vec::new();
    for candidate in &candidates {
        if kept_ids.contains(&candidate.id) {
            continue;
        }
        let dir = backups_dir.join(&candidate.id);
        let trash = backups_dir.join(format!(".trash-{}", uuid_v4()));
        if std::fs::rename(&dir, &trash).is_ok() {
            let _ = std::fs::remove_dir_all(&trash);
            deleted_backups.push(candidate.id.clone());
        } else {
            return Err(BackupError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("failed to remove old backup {}", candidate.id),
            )));
        }
    }
    sync_dir(&backups_dir);

    // Garbage-collect shared backup objects not referenced by any kept backup.
    let mut referenced = std::collections::HashSet::new();
    for candidate in &candidates {
        if kept_ids.contains(&candidate.id) {
            for digest in &candidate.objects {
                referenced.insert(digest.clone());
            }
        }
    }
    let mut deleted_objects = 0usize;
    let sha_dir = backups_dir.join("objects").join("sha256");
    if let Ok(buckets) = std::fs::read_dir(&sha_dir) {
        for bucket in buckets.flatten() {
            if !bucket.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(bucket.path()) {
                for file in files.flatten() {
                    if !file.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        continue;
                    }
                    let name = file.file_name().to_string_lossy().into_owned();
                    if !referenced.contains(&name) && std::fs::remove_file(file.path()).is_ok() {
                        deleted_objects += 1;
                    }
                }
            }
        }
    }

    Ok(PruneReport {
        deleted_backups,
        deleted_objects,
        kept: kept_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_stamp_formats_epoch_and_known_time() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        // 2026-12-25T08:30:00Z
        assert_eq!(utc_stamp(1_798_187_400_000), "20261225T083000Z");
    }

    #[test]
    fn retention_order_prefers_newest_then_before_kinds_at_ties() {
        let list = vec![
            ("auto".to_string(), 100, BackupKind::Auto),
            ("manual".to_string(), 100, BackupKind::Manual),
            ("before-migration".to_string(), 100, BackupKind::BeforeMigration),
            ("before-upgrade".to_string(), 100, BackupKind::BeforeUpgrade),
            ("newer-auto".to_string(), 200, BackupKind::Auto),
        ];
        let order = retention_order(&list);
        assert_eq!(
            order,
            vec![
                "newer-auto",
                "before-upgrade",
                "before-migration",
                "manual",
                "auto"
            ]
        );
    }
}
