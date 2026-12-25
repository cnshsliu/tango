//! Verified content-addressed object store (SHA-256).
//!
//! Objects live under `<root>/objects/sha256/<first2>/<digest>` and are written
//! through `<root>/objects/tmp/<uuid>` with fsync + rename. All digests are
//! validated (64 lowercase hex characters) before being used in a path.

use std::collections::HashSet;
use std::fmt;
use std::fs::OpenOptions;
#[cfg(unix)]
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::events::{Actor, NewEvent};
use crate::paths::{hex, SwarmRoot};
use crate::store::{Store, StoreError};
use crate::util::uuid_v4;

/// The entity that references an object in `object_refs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectOwner {
    pub kind: String,
    pub id: String,
}

/// A problem found by [`ObjectStore::scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectIssue {
    MissingFile { digest: String },
    SizeMismatch { digest: String, db_size: u64, disk_size: u64 },
    DigestMismatch { digest: String },
    OrphanFile { path: PathBuf },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcReport {
    pub deleted_objects: usize,
    pub deleted_tmp: usize,
    pub scanned_issues: usize,
}

#[derive(Debug)]
pub enum ObjectError {
    Io(std::io::Error),
    Store(StoreError),
    Invalid(String),
    Corrupt(String),
    NotFound(String),
}

impl fmt::Display for ObjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjectError::Io(e) => write!(f, "object io error: {e}"),
            ObjectError::Store(e) => write!(f, "object store error: {e}"),
            ObjectError::Invalid(msg) => write!(f, "invalid object operation: {msg}"),
            ObjectError::Corrupt(msg) => write!(f, "corrupt object: {msg}"),
            ObjectError::NotFound(msg) => write!(f, "object not found: {msg}"),
        }
    }
}

impl std::error::Error for ObjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ObjectError::Io(e) => Some(e),
            ObjectError::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ObjectError {
    fn from(e: std::io::Error) -> Self {
        ObjectError::Io(e)
    }
}

impl From<StoreError> for ObjectError {
    fn from(e: StoreError) -> Self {
        ObjectError::Store(e)
    }
}

impl From<rusqlite::Error> for ObjectError {
    fn from(e: rusqlite::Error) -> Self {
        ObjectError::Store(StoreError::Sqlite(e))
    }
}

/// Computes the lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Returns true when `digest` is exactly 64 lowercase hexadecimal characters.
pub fn is_valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// CAS path for `digest` under an objects directory (`<objects_dir>/sha256/ab/<digest>`).
///
/// Only call with a validated digest; invalid input maps to a non-existent
/// sentinel path that never escapes `objects_dir`.
pub fn cas_path(objects_dir: &Path, digest: &str) -> PathBuf {
    let sha_dir = objects_dir.join("sha256");
    if is_valid_digest(digest) {
        sha_dir.join(&digest[..2]).join(digest)
    } else {
        sha_dir.join("invalid")
    }
}

/// Writes `bytes` atomically into a CAS rooted at `objects_dir`, verifying any
/// existing object with the same digest. Shared with backup/shadow object stores.
pub fn write_atomic_cas(objects_dir: &Path, bytes: &[u8]) -> Result<(String, u64), ObjectError> {
    let digest = sha256_hex(bytes);
    let size = bytes.len() as u64;
    let target = cas_path(objects_dir, &digest);
    if target.exists() {
        verify_file(&target, &digest, Some(size))?;
        return Ok((digest, size));
    }

    let tmp_dir = objects_dir.join("tmp");
    ensure_private_dir(objects_dir)?;
    ensure_private_dir(&objects_dir.join("sha256"))?;
    ensure_private_dir(&tmp_dir)?;
    if let Some(parent) = target.parent() {
        ensure_private_dir(parent)?;
    }

    let tmp_path = tmp_dir.join(uuid_v4());
    let result = (|| -> Result<(), ObjectError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        restrict_file_private(&tmp_path)?;

        if target.exists() {
            let _ = std::fs::remove_file(&tmp_path);
            verify_file(&target, &digest, Some(size))?;
            return Ok(());
        }
        match std::fs::rename(&tmp_path, &target) {
            Ok(()) => {}
            Err(e) => {
                // A concurrent writer may have created the target between the
                // check and the rename (notably on Windows, where rename fails).
                if target.exists() {
                    let _ = std::fs::remove_file(&tmp_path);
                    verify_file(&target, &digest, Some(size))?;
                    return Ok(());
                }
                return Err(ObjectError::Io(e));
            }
        }
        sync_parent_dir(target.parent().unwrap_or(objects_dir))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result?;
    Ok((digest, size))
}

pub struct ObjectStore {
    root: PathBuf,
    objects_dir: PathBuf,
    tmp_dir: PathBuf,
}

impl ObjectStore {
    pub fn new(root: &SwarmRoot) -> Self {
        let objects_dir = root.objects_dir();
        let tmp_dir = objects_dir.join("tmp");
        Self {
            root: root.path().to_path_buf(),
            objects_dir,
            tmp_dir,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn objects_dir(&self) -> &Path {
        &self.objects_dir
    }

    pub fn path_for(&self, digest: &str) -> PathBuf {
        cas_path(&self.objects_dir, digest)
    }

    fn checked_path_for(&self, digest: &str) -> Result<PathBuf, ObjectError> {
        validate_digest(digest)?;
        Ok(self.path_for(digest))
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp_dir
    }

    pub fn put_bytes(&self, bytes: &[u8]) -> Result<(String, u64), ObjectError> {
        write_atomic_cas(&self.objects_dir, bytes)
    }

    pub fn read_verified(&self, digest: &str) -> Result<Vec<u8>, ObjectError> {
        let path = self.checked_path_for(digest)?;
        let data = match std::fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(ObjectError::NotFound(format!(
                    "object {digest} is missing ({e})"
                )));
            }
            Err(e) => return Err(ObjectError::Io(e)),
        };
        let actual = sha256_hex(&data);
        if actual != digest {
            return Err(ObjectError::Corrupt(format!(
                "object {digest} digest mismatch (computed {actual})"
            )));
        }
        Ok(data)
    }

    /// Stores the bytes and atomically registers the object, a reference for
    /// `owner`/`role`, and an `object.put` event in one SQLite transaction.
    ///
    /// If the transaction fails the file may remain as an orphan; GC/scan handle it.
    pub fn publish_and_register(
        &self,
        store: &mut Store,
        bytes: &[u8],
        owner: ObjectOwner,
        role: &str,
        actor: Actor,
        now_ms: i64,
    ) -> Result<String, ObjectError> {
        let (digest, size) = self.put_bytes(bytes)?;
        let size_i = i64::try_from(size)
            .map_err(|_| ObjectError::Invalid(format!("object size out of range: {size}")))?;
        let payload = serde_json::json!({
            "digest": digest,
            "size": size,
            "ownerKind": owner.kind,
            "ownerId": owner.id,
            "role": role,
        });
        store.write_tx(actor, now_ms, |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO objects(digest,size,created_at_ms) VALUES(?1,?2,?3)",
                params![&digest, size_i, now_ms],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
                 VALUES(?1,?2,?3,?4,?5)",
                params![&owner.kind, &owner.id, role, &digest, now_ms],
            )?;
            Ok((
                (),
                vec![NewEvent::new("object.put", payload.clone())],
            ))
        })?;
        Ok(digest)
    }

    pub fn add_ref(
        store: &mut Store,
        owner: &ObjectOwner,
        role: &str,
        digest: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        if !is_valid_digest(digest) {
            return Err(StoreError::Invalid(format!(
                "invalid object digest: {digest}"
            )));
        }
        store.connection().execute(
            "INSERT OR REPLACE INTO object_refs(owner_kind,owner_id,role,digest,created_at_ms) \
             VALUES(?1,?2,?3,?4,?5)",
            params![&owner.kind, &owner.id, role, digest, now_ms],
        )?;
        Ok(())
    }

    /// Removes unreferenced objects older than the safety window and stale tmp
    /// files. Database rows are deleted in one transaction; files are removed
    /// only after the commit.
    pub fn gc(
        &self,
        store: &mut Store,
        now_ms: i64,
        safety_window_ms: i64,
    ) -> Result<GcReport, ObjectError> {
        let cutoff = now_ms.saturating_sub(safety_window_ms.max(0));
        let stale_tmp = self.collect_stale_tmp(cutoff)?;

        let deleted_digests = store.write_tx(Actor::runtime(), now_ms, |tx| {
            let candidates: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT o.digest FROM objects o \
                     WHERE o.created_at_ms < ?1 \
                       AND NOT EXISTS (SELECT 1 FROM object_refs r WHERE r.digest = o.digest) \
                     ORDER BY o.digest",
                )?;
                let rows = stmt.query_map([cutoff], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                out
            };
            for digest in &candidates {
                tx.execute("DELETE FROM objects WHERE digest=?1", params![digest])?;
            }
            let events = if candidates.is_empty() && stale_tmp.is_empty() {
                Vec::new()
            } else {
                vec![NewEvent::new(
                    "object.gc",
                    serde_json::json!({
                        "deletedObjects": candidates.len(),
                        "deletedTmp": stale_tmp.len(),
                        "digests": &candidates,
                    }),
                )]
            };
            Ok((candidates, events))
        })?;

        for digest in &deleted_digests {
            let path = self.path_for(digest);
            let _ = std::fs::remove_file(path);
        }
        let mut deleted_tmp = 0usize;
        for path in &stale_tmp {
            if std::fs::remove_file(path).is_ok() {
                deleted_tmp += 1;
            }
        }

        let scanned_issues = self.scan(store)?.len();
        Ok(GcReport {
            deleted_objects: deleted_digests.len(),
            deleted_tmp,
            scanned_issues,
        })
    }

    fn collect_stale_tmp(&self, cutoff_ms: i64) -> Result<Vec<PathBuf>, ObjectError> {
        let mut stale = Vec::new();
        let entries = match std::fs::read_dir(&self.tmp_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(stale),
            Err(e) => return Err(ObjectError::Io(e)),
        };
        for entry in entries {
            let entry = entry?;
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(ObjectError::Io(e)),
            };
            if !meta.is_file() {
                continue;
            }
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(elapsed) = modified.duration_since(UNIX_EPOCH) else {
                continue;
            };
            let mtime_ms = i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX);
            if mtime_ms < cutoff_ms {
                stale.push(entry.path());
            }
        }
        stale.sort();
        Ok(stale)
    }

    pub fn scan(&self, store: &Store) -> Result<Vec<ObjectIssue>, ObjectError> {
        self.scan_connection(store.connection())
    }

    /// Read-only scan against an existing connection (used by `doctor` while a
    /// runtime may be running).
    pub fn scan_connection(
        &self,
        conn: &rusqlite::Connection,
    ) -> Result<Vec<ObjectIssue>, ObjectError> {
        let mut issues = Vec::new();
        let rows: Vec<(String, i64)> = {
            let mut stmt = conn.prepare("SELECT digest, size FROM objects ORDER BY digest")?;
            let mapped = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            let mut out = Vec::new();
            for row in mapped {
                out.push(row?);
            }
            out
        };

        let mut expected_paths = HashSet::with_capacity(rows.len());
        for (digest, size_i) in rows {
            let db_size = u64::try_from(size_i).map_err(|_| {
                ObjectError::Corrupt(format!("object {digest} has negative size {size_i}"))
            })?;
            if !is_valid_digest(&digest) {
                issues.push(ObjectIssue::DigestMismatch { digest });
                continue;
            }
            let path = self.path_for(&digest);
            expected_paths.insert(path.clone());
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    issues.push(ObjectIssue::MissingFile { digest });
                    continue;
                }
                Err(e) => return Err(ObjectError::Io(e)),
            };
            let disk_size = meta.len();
            if disk_size != db_size {
                issues.push(ObjectIssue::SizeMismatch {
                    digest,
                    db_size,
                    disk_size,
                });
                continue;
            }
            let data = match std::fs::read(&path) {
                Ok(d) => d,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    issues.push(ObjectIssue::MissingFile { digest });
                    continue;
                }
                Err(e) => return Err(ObjectError::Io(e)),
            };
            if sha256_hex(&data) != digest {
                issues.push(ObjectIssue::DigestMismatch { digest });
            }
        }

        let sha_dir = self.objects_dir.join("sha256");
        let mut files = Vec::new();
        collect_files(&sha_dir, &mut files)?;
        files.sort();
        for path in files {
            if !expected_paths.contains(&path) {
                issues.push(ObjectIssue::OrphanFile { path });
            }
        }
        Ok(issues)
    }

    /// Verifies `digest` in this store and atomically writes the same bytes into
    /// the destination CAS rooted at `dest_root` (`<dest_root>/sha256/ab/<digest>`).
    pub fn copy_verified_to(&self, digest: &str, dest_root: &Path) -> Result<u64, ObjectError> {
        let bytes = self.read_verified(digest)?;
        let (written_digest, size) = write_atomic_cas(dest_root, &bytes)?;
        if written_digest != digest {
            return Err(ObjectError::Corrupt(format!(
                "copied object digest {written_digest} does not match {digest}"
            )));
        }
        Ok(size)
    }
}

fn validate_digest(digest: &str) -> Result<(), ObjectError> {
    if is_valid_digest(digest) {
        Ok(())
    } else {
        Err(ObjectError::Invalid(format!(
            "invalid object digest: {digest}"
        )))
    }
}

fn verify_file(path: &Path, digest: &str, expected_size: Option<u64>) -> Result<(), ObjectError> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(ObjectError::NotFound(format!(
                "object {digest} is missing ({e})"
            )));
        }
        Err(e) => return Err(ObjectError::Io(e)),
    };
    if let Some(expected) = expected_size {
        if data.len() as u64 != expected {
            return Err(ObjectError::Corrupt(format!(
                "existing object {digest} has size {} (expected {expected})",
                data.len()
            )));
        }
    }
    let actual = sha256_hex(&data);
    if actual != digest {
        return Err(ObjectError::Corrupt(format!(
            "object {digest} digest mismatch (computed {actual})"
        )));
    }
    Ok(())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ObjectError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(ObjectError::Io(e)),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            out.push(path);
        }
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<(), ObjectError> {
    std::fs::create_dir_all(path)?;
    crate::paths::restrict_root_permissions(path)?;
    Ok(())
}

#[cfg(unix)]
fn restrict_file_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn restrict_file_private(path: &Path) -> std::io::Result<()> {
    crate::win_acl::apply_current_user_only(path)
}

#[cfg(not(any(unix, windows)))]
fn restrict_file_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) -> Result<(), ObjectError> {
    let handle = File::open(dir)?;
    handle.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) -> Result<(), ObjectError> {
    Ok(())
}
