//! Fail-safe runtime upgrades: pre-upgrade backup, protocol guard, transactional
//! migration with rollback, and offline rollback to the pre-upgrade backup.

use std::fmt;
use std::fs::OpenOptions;
#[cfg(unix)]
use std::fs::File;
use std::io::Write;
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::backup::{create_backup, verify_backup, BackupError, BackupKind};
use crate::events::{Actor, NewEvent};
use crate::lifecycle::{LockError, RootLock};
use crate::paths::{restrict_file_permissions, restrict_root_permissions, SwarmRoot};
use crate::protocol::PROTOCOL_VERSION;
use crate::restore::{activate_verified_shadow_locked, prepare_shadow, RestoreError};
use crate::store::migrations::{Migration, SCHEMA_VERSION_LATEST};
use crate::store::{Store, StoreError};
use crate::util::uuid_v4;

pub const EXIT_UPGRADE_RESTART: i32 = 75;
const UPGRADE_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpgradePhase {
    Prepared,
    Migrating,
    Completed,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeState {
    pub format_version: u32,
    pub phase: UpgradePhase,
    pub from_runtime_version: String,
    pub target_runtime_version: String,
    pub from_schema_version: i64,
    pub target_schema_version: i64,
    pub protocol_version: u32,
    pub pre_upgrade_backup_id: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub error: Option<String>,
    /// Snapshot kept until the new Runtime finishes starting; used to recover
    /// from a startup failure after migration committed.
    #[serde(default)]
    pub rollback_snapshot: Option<String>,
}

impl UpgradeState {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootUpgradeResult {
    Migrated,
    AlreadyCurrent,
    NeverStarted,
    RecoveredStartupFailure,
}

#[derive(Debug, Clone)]
pub struct BootUpgradeOutcome {
    pub result: BootUpgradeResult,
    pub state: Option<UpgradeState>,
}

#[derive(Debug, Clone)]
pub struct UpgradeRollbackReport {
    pub activated: bool,
    pub backup_id: String,
    pub replaced_dir: std::path::PathBuf,
}

#[derive(Debug)]
pub enum UpgradeError {
    Io(std::io::Error),
    Backup(BackupError),
    Store(StoreError),
    Restore(RestoreError),
    Busy,
    Invalid(String),
    UnsupportedProtocol {
        state_protocol: u32,
        supported: Vec<u32>,
    },
    MigrationFailed {
        version: i64,
        error: String,
    },
    RollbackFailed(String),
}

impl fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpgradeError::Io(e) => write!(f, "upgrade io error: {e}"),
            UpgradeError::Backup(e) => write!(f, "upgrade backup error: {e}"),
            UpgradeError::Store(e) => write!(f, "upgrade store error: {e}"),
            UpgradeError::Restore(e) => write!(f, "upgrade restore error: {e}"),
            UpgradeError::Busy => f.write_str("runtime is not idle for upgrade"),
            UpgradeError::Invalid(m) => write!(f, "invalid upgrade operation: {m}"),
            UpgradeError::UnsupportedProtocol {
                state_protocol,
                supported,
            } => write!(
                f,
                "upgrade state protocol version {state_protocol} is not supported (supported: {supported:?})"
            ),
            UpgradeError::MigrationFailed { version, error } => {
                write!(f, "migration {version} failed: {error}")
            }
            UpgradeError::RollbackFailed(m) => write!(f, "upgrade rollback failed: {m}"),
        }
    }
}

impl std::error::Error for UpgradeError {}

impl From<std::io::Error> for UpgradeError {
    fn from(e: std::io::Error) -> Self {
        UpgradeError::Io(e)
    }
}

impl From<BackupError> for UpgradeError {
    fn from(e: BackupError) -> Self {
        UpgradeError::Backup(e)
    }
}

impl From<StoreError> for UpgradeError {
    fn from(e: StoreError) -> Self {
        UpgradeError::Store(e)
    }
}

impl From<RestoreError> for UpgradeError {
    fn from(e: RestoreError) -> Self {
        UpgradeError::Restore(e)
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), UpgradeError> {
    std::fs::create_dir_all(path)?;
    let _ = restrict_root_permissions(path);
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), UpgradeError> {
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

pub fn read_state(root: &SwarmRoot) -> Result<Option<UpgradeState>, UpgradeError> {
    let path = root.upgrade_state();
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| UpgradeError::Invalid(format!("upgrade.json parse failed: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn write_state_atomic(root: &SwarmRoot, state: &UpgradeState) -> Result<(), UpgradeError> {
    let path = root.upgrade_state();
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| UpgradeError::Invalid(format!("serialize upgrade state: {e}")))?;
    let tmp = root
        .path()
        .join(format!("upgrade.json.tmp-{}", uuid_v4()));
    write_private_file(&tmp, &bytes)?;
    std::fs::rename(&tmp, &path)?;
    #[cfg(unix)]
    if let Ok(dir) = File::open(root.path()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub fn prepare_upgrade(
    root: &SwarmRoot,
    target_version: &str,
    idle: bool,
    now_ms: i64,
    runtime_version: &str,
    schema_version: i64,
) -> Result<UpgradeState, UpgradeError> {
    if !idle {
        return Err(UpgradeError::Busy);
    }
    if target_version.trim().is_empty() {
        return Err(UpgradeError::Invalid(
            "target version must not be empty".into(),
        ));
    }
    let summary = create_backup(
        root,
        BackupKind::BeforeUpgrade,
        now_ms,
        runtime_version,
        schema_version,
    )?;
    let report = verify_backup(root, &summary.id)?;
    if !report.ok {
        return Err(UpgradeError::Invalid(format!(
            "pre-upgrade backup verification failed: {}",
            report.errors.join("; ")
        )));
    }
    let state = UpgradeState {
        format_version: UPGRADE_FORMAT_VERSION,
        phase: UpgradePhase::Prepared,
        from_runtime_version: runtime_version.to_string(),
        target_runtime_version: target_version.to_string(),
        from_schema_version: schema_version,
        target_schema_version: schema_version,
        protocol_version: PROTOCOL_VERSION,
        pre_upgrade_backup_id: summary.id,
        created_at_ms: now_ms,
        error: None,
        rollback_snapshot: None,
    };
    write_state_atomic(root, &state)?;
    Ok(state)
}

fn parse_version(value: &str) -> Vec<u64> {
    value
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn version_less(current: &str, target: &str) -> bool {
    let a = parse_version(current);
    let b = parse_version(target);
    let len = a.len().max(b.len());
    for index in 0..len {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        if left != right {
            return left < right;
        }
    }
    false
}

fn disk_schema_version(path: &Path) -> Result<i64, UpgradeError> {
    if !path.exists() {
        return Ok(0);
    }
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| UpgradeError::Store(StoreError::Sqlite(e)))?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| UpgradeError::Store(StoreError::Sqlite(e)))?;
    Ok(version)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), UpgradeError> {
    if !src.exists() {
        return Ok(());
    }
    ensure_private_dir(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path)?;
        if meta.is_dir() {
            copy_tree(&src_path, &dst_path)?;
        } else if meta.is_file() {
            let _ = std::fs::copy(&src_path, &dst_path)?;
            let _ = restrict_file_permissions(&dst_path, 0o600);
        }
    }
    Ok(())
}

fn remove_dir_if_exists(path: &Path) -> Result<(), UpgradeError> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn restore_snapshot(root: &SwarmRoot, snapshot: &Path) -> Result<(), UpgradeError> {
    remove_dir_if_exists(&root.db_dir())?;
    remove_dir_if_exists(&root.objects_dir())?;
    copy_tree(&snapshot.join("db"), &root.db_dir())?;
    copy_tree(&snapshot.join("objects"), &root.objects_dir())?;
    Ok(())
}

pub fn run_pending_boot(
    root: &SwarmRoot,
    runtime_version: &str,
    protocol_version: u32,
    supported_protocols: &[u32],
    migrations: &[Migration],
    now_ms: i64,
) -> Result<Option<BootUpgradeOutcome>, UpgradeError> {
    let _ = protocol_version;
    let Some(mut state) = read_state(root)? else {
        return Ok(None);
    };
    match state.phase {
        UpgradePhase::Completed | UpgradePhase::RolledBack => {
            return Ok(Some(BootUpgradeOutcome {
                result: BootUpgradeResult::NeverStarted,
                state: Some(state),
            }))
        }
        UpgradePhase::Migrating => {
            // A previous boot migrated successfully but never completed startup.
            // Restore the pre-upgrade snapshot and let the old runtime boot.
            if let Some(snapshot_name) = state.rollback_snapshot.clone() {
                let snapshot = root.restore_dir().join(&snapshot_name);
                restore_snapshot(root, &snapshot)?;
                let _ = std::fs::remove_dir_all(&snapshot);
                state.phase = UpgradePhase::RolledBack;
                state.error = Some(
                    "runtime startup did not complete after migration; restored pre-upgrade snapshot"
                        .into(),
                );
                state.rollback_snapshot = None;
                let _ = write_state_atomic(root, &state);
                let schema = disk_schema_version(&root.db_path()).unwrap_or(0);
                if schema > 0 && root.db_path().exists() {
                    if let Ok(mut store) = Store::open(&root.db_path(), schema.max(schema)) {
                        let _ = store.write_tx(Actor::runtime(), now_ms, |_| {
                            Ok((
                                (),
                                vec![NewEvent::new(
                                    "upgrade.startup_failed_rolled_back",
                                    serde_json::json!({
                                        "fromRuntimeVersion": state.from_runtime_version,
                                        "targetRuntimeVersion": state.target_runtime_version,
                                        "backupId": state.pre_upgrade_backup_id,
                                    }),
                                )],
                            ))
                        });
                    }
                }
                return Ok(Some(BootUpgradeOutcome {
                    result: BootUpgradeResult::RecoveredStartupFailure,
                    state: Some(state),
                }));
            }
        }
        UpgradePhase::Prepared => {}
    }
    if !supported_protocols.contains(&state.protocol_version) {
        return Err(UpgradeError::UnsupportedProtocol {
            state_protocol: state.protocol_version,
            supported: supported_protocols.to_vec(),
        });
    }
    // An older binary sees a prepared upgrade targeting a newer version: stay
    // on the current binary, record the interruption, and leave state intact.
    if version_less(runtime_version, &state.target_runtime_version) {
        if root.db_path().exists() {
            let mut store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST.max(disk_schema_version(&root.db_path())?))?;
            store.write_tx(Actor::runtime(), now_ms, |_| {
                Ok((
                    (),
                    vec![NewEvent::new(
                        "upgrade.interrupted",
                        serde_json::json!({
                            "fromRuntimeVersion": runtime_version,
                            "targetRuntimeVersion": state.target_runtime_version,
                            "backupId": state.pre_upgrade_backup_id,
                        }),
                    )],
                ))
            })?;
        }
        return Ok(Some(BootUpgradeOutcome {
            result: BootUpgradeResult::AlreadyCurrent,
            state: Some(state),
        }));
    }

    let current_schema = disk_schema_version(&root.db_path())?;
    let target_schema = migrations.iter().map(|m| m.version).max().unwrap_or(0);
    state.target_schema_version = target_schema.max(current_schema);
    if target_schema <= current_schema {
        state.phase = UpgradePhase::Completed;
        write_state_atomic(root, &state)?;
        if root.db_path().exists() {
            let mut store = Store::open(&root.db_path(), current_schema)?;
            let _ = store.write_tx(Actor::runtime(), now_ms, |_| {
                Ok((
                    (),
                    vec![NewEvent::new(
                        "upgrade.completed",
                        serde_json::json!({
                            "fromRuntimeVersion": state.from_runtime_version,
                            "targetRuntimeVersion": runtime_version,
                            "schemaVersion": current_schema,
                            "backupId": state.pre_upgrade_backup_id,
                        }),
                    )],
                ))
            });
        }
        let _ = std::fs::remove_file(root.upgrade_state());
        return Ok(Some(BootUpgradeOutcome {
            result: BootUpgradeResult::AlreadyCurrent,
            state: Some(state),
        }));
    }

    // Preserve a local snapshot of live DB/objects in case migration fails.
    ensure_private_dir(&root.restore_dir())?;
    let snapshot = root.restore_dir().join(format!(".upgrade-snap-{}", uuid_v4()));
    ensure_private_dir(&snapshot)?;
    copy_tree(&root.db_dir(), &snapshot.join("db"))?;
    copy_tree(&root.objects_dir(), &snapshot.join("objects"))?;

    state.phase = UpgradePhase::Migrating;
    state.target_schema_version = target_schema;
    state.error = None;
    write_state_atomic(root, &state)?;

    let migration_result = (|| -> Result<(), UpgradeError> {
        let supported = target_schema.max(current_schema);
        let mut store = Store::open(&root.db_path(), supported)?;
        store.migrate_with(migrations)?;
        Ok(())
    })();

    match migration_result {
        Ok(()) => {
            // Keep Migrating + snapshot until `complete_boot` confirms that the
            // new Runtime finished starting; a crash before that is rolled back
            // on the next boot.
            state.phase = UpgradePhase::Migrating;
            state.rollback_snapshot = Some(
                snapshot
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            write_state_atomic(root, &state)?;
            Ok(Some(BootUpgradeOutcome {
                result: BootUpgradeResult::Migrated,
                state: Some(state),
            }))
        }
        Err(error) => {
            let (version, detail) = match &error {
                UpgradeError::Store(StoreError::MigrationFailed { version, error }) => {
                    let name = migrations
                        .iter()
                        .find(|m| m.version == *version)
                        .map(|m| m.name)
                        .unwrap_or("unknown");
                    (
                        *version,
                        format!("migration {version} ({name}) failed: {error}"),
                    )
                }
                other => (0, other.to_string()),
            };
            let restore_result = restore_snapshot(root, &snapshot);
            let _ = std::fs::remove_dir_all(&snapshot);
            match restore_result {
                Ok(()) => {
                    state.phase = UpgradePhase::RolledBack;
                    state.error = Some(detail.clone());
                    let _ = write_state_atomic(root, &state);
                    Err(UpgradeError::MigrationFailed {
                        version,
                        error: detail,
                    })
                }
                Err(rollback_error) => {
                    state.phase = UpgradePhase::RolledBack;
                    state.error = Some(format!(
                        "{detail}; rollback failed: {rollback_error}"
                    ));
                    let _ = write_state_atomic(root, &state);
                    Err(UpgradeError::RollbackFailed(format!(
                        "{detail}; rollback failed: {rollback_error}"
                    )))
                }
            }
        }
    }
}

/// Called by the lifecycle thread after the new Runtime has opened its store,
/// bound IPC and written runtime metadata. Only then is the upgrade committed.
pub fn complete_boot(
    root: &SwarmRoot,
    runtime_version: &str,
    now_ms: i64,
) -> Result<(), UpgradeError> {
    let Some(mut state) = read_state(root)? else {
        return Ok(());
    };
    if state.phase != UpgradePhase::Migrating {
        return Ok(());
    }
    if root.db_path().exists() {
        let schema = disk_schema_version(&root.db_path())?;
        let mut store = Store::open(&root.db_path(), schema)?;
        store.write_tx(Actor::runtime(), now_ms, |_| {
            Ok((
                (),
                vec![NewEvent::new(
                    "upgrade.completed",
                    serde_json::json!({
                        "fromRuntimeVersion": state.from_runtime_version,
                        "targetRuntimeVersion": runtime_version,
                        "fromSchemaVersion": state.from_schema_version,
                        "schemaVersion": schema,
                        "backupId": state.pre_upgrade_backup_id,
                    }),
                )],
            ))
        })?;
    }
    if let Some(snapshot_name) = state.rollback_snapshot.take() {
        let snapshot = root.restore_dir().join(snapshot_name);
        let _ = std::fs::remove_dir_all(snapshot);
    }
    state.phase = UpgradePhase::Completed;
    let _ = write_state_atomic(root, &state);
    let _ = std::fs::remove_file(root.upgrade_state());
    Ok(())
}

/// Extracts a semantic version token from `--version` output (for example
/// `tango-swarm-runtime 0.4.0` or `{"version":"0.4.0"}`).
pub fn parse_version_output(output: &str) -> Option<String> {
    for part in output.split(|c: char| {
        !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
    }) {
        let candidate = part.trim_matches(|c: char| !c.is_ascii_digit());
        let numeric = candidate
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .count();
        if numeric >= 2 && candidate.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Probes a candidate binary path (typically the installed/replaced Tango
/// distribution or explicit `upgradeBinary`); returns its newer version when
/// adoption is warranted.
pub fn probe_newer_binary(
    candidate: &Path,
    current_version: &str,
) -> Result<Option<String>, UpgradeError> {
    if !candidate.exists() {
        return Ok(None);
    }
    let output = std::process::Command::new(candidate)
        .arg("--version")
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let Some(version) = parse_version_output(&combined) else {
        return Ok(None);
    };
    if version_less(current_version, &version) {
        Ok(Some(version))
    } else {
        Ok(None)
    }
}

pub fn rollback_upgrade(root: &SwarmRoot) -> Result<UpgradeRollbackReport, UpgradeError> {
    let _start_lock = match RootLock::acquire_start(root) {
        Ok(lock) => lock,
        Err(LockError::Held) => return Err(UpgradeError::Busy),
        Err(LockError::Io(e)) => return Err(UpgradeError::Io(e)),
    };
    let _runtime_lock = match RootLock::acquire(root) {
        Ok(lock) => lock,
        Err(LockError::Held) => return Err(UpgradeError::Busy),
        Err(LockError::Io(e)) => return Err(UpgradeError::Io(e)),
    };
    let mut state = read_state(root)?
        .ok_or_else(|| UpgradeError::Invalid("no pending upgrade state".into()))?;
    if state.pre_upgrade_backup_id.is_empty() {
        return Err(UpgradeError::Invalid(
            "upgrade state has no pre-upgrade backup".into(),
        ));
    }
    let report = prepare_shadow(root, &state.pre_upgrade_backup_id, None)?;
    if !report.ok {
        return Err(UpgradeError::Invalid(format!(
            "pre-upgrade backup shadow verification failed: {}",
            report.errors.join("; ")
        )));
    }
    let activation =
        activate_verified_shadow_locked(root, &report.shadow_id, None)?;
    state.phase = UpgradePhase::RolledBack;
    write_state_atomic(root, &state)?;
    Ok(UpgradeRollbackReport {
        activated: activation.activated,
        backup_id: state.pre_upgrade_backup_id,
        replaced_dir: activation.replaced_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_is_numeric() {
        assert!(version_less("0.3.0", "0.4.0"));
        assert!(version_less("0.3.9", "0.3.10"));
        assert!(!version_less("0.4.0", "0.4.0"));
        assert!(!version_less("0.5.0", "0.4.9"));
    }

    #[test]
    fn exit_code_is_75() {
        assert_eq!(EXIT_UPGRADE_RESTART, 75);
        assert!(crate::util::now_ms() > 0);
    }
}
