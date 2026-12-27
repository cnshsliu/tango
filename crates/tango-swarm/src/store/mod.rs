//! SQLite store: connection setup, versioned migrations, and atomic writes.

pub mod migrations;

use std::fmt;
use std::path::Path;
use std::time::Duration;

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    params, params_from_iter, Connection, OpenFlags, OptionalExtension, Transaction,
    TransactionBehavior,
};

use crate::events::{insert_event_with_id, Actor, EventRecord, NewEvent};
use crate::util::{now_ms, uuid_v4};

use migrations::{checksum, Migration, MIGRATIONS};

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Invalid(String),
    Corrupt(String),
    SchemaTooNew { found: i64, supported: i64 },
    MigrationChecksum { version: i64 },
    MigrationFailed { version: i64, error: String },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StoreError::Io(e) => write!(f, "io error: {e}"),
            StoreError::Invalid(msg) => write!(f, "invalid store operation: {msg}"),
            StoreError::Corrupt(msg) => write!(f, "corrupt database: {msg}"),
            StoreError::SchemaTooNew { found, supported } => write!(
                f,
                "database schema version {found} is newer than supported version {supported}"
            ),
            StoreError::MigrationChecksum { version } => write!(
                f,
                "migration {version} checksum does not match the recorded checksum"
            ),
            StoreError::MigrationFailed { version, error } => {
                write!(f, "migration {version} failed: {error}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Sqlite(e) => Some(e),
            StoreError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// A writable SQLite store. The Engine owns the single writer connection.
pub struct Store {
    conn: Connection,
    supported_schema: i64,
}

impl Store {
    /// Opens (creating if needed) the database file and verifies its integrity.
    pub fn open(path: &Path, supported_schema: i64) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let check: String = conn
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .map_err(|e| StoreError::Corrupt(format!("quick_check failed: {e}")))?;
        if check != "ok" {
            return Err(StoreError::Corrupt(format!("quick_check: {check}")));
        }
        configure_write_connection(&conn)?;
        Ok(Self {
            conn,
            supported_schema,
        })
    }

    /// Opens a read-only connection for queries outside the Engine thread.
    pub fn open_readonly(path: &Path) -> Result<Connection, StoreError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        Ok(conn)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Current schema version recorded in `PRAGMA user_version`.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Applies the compiled-in migrations.
    pub fn migrate(&mut self) -> Result<(), StoreError> {
        self.migrate_with(MIGRATIONS)
    }

    /// Applies migrations from an explicit list (used by tests and upgrades).
    pub fn migrate_with(&mut self, migrations: &[Migration]) -> Result<(), StoreError> {
        let latest = migrations.iter().map(|m| m.version).max().unwrap_or(0);
        let supported = self.supported_schema.min(latest);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let user_version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version > supported {
            return Err(StoreError::SchemaTooNew {
                found: user_version,
                supported,
            });
        }

        let has_migrations_table = table_exists(&tx, "schema_migrations")?;
        if has_migrations_table {
            let mut applied_max = 0i64;
            let rows = {
                let mut stmt =
                    tx.prepare("SELECT version, checksum FROM schema_migrations ORDER BY version")?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            for (version, stored) in rows {
                applied_max = applied_max.max(version);
                match migrations.iter().find(|m| m.version == version) {
                    Some(m) => {
                        if stored != checksum(m.sql) {
                            return Err(StoreError::MigrationChecksum { version });
                        }
                    }
                    None => {
                        if version > supported {
                            return Err(StoreError::SchemaTooNew {
                                found: version,
                                supported,
                            });
                        }
                        return Err(StoreError::Corrupt(format!(
                            "schema_migrations contains unknown version {version}"
                        )));
                    }
                }
            }
            if applied_max != user_version {
                return Err(StoreError::Corrupt(format!(
                    "PRAGMA user_version {user_version} does not match schema_migrations max {applied_max}"
                )));
            }
        } else if user_version != 0 {
            return Err(StoreError::Corrupt(format!(
                "PRAGMA user_version is {user_version} but schema_migrations is missing"
            )));
        }

        let mut current = user_version;
        for m in migrations {
            if m.version <= current {
                continue;
            }
            let result = (|| -> Result<(), StoreError> {
                tx.execute_batch(m.sql)?;
                tx.execute(
                    "INSERT INTO schema_migrations(version,name,checksum,applied_at_ms) \
                     VALUES(?1,?2,?3,?4)",
                    params![m.version, m.name, checksum(m.sql), now_ms()],
                )?;
                tx.execute_batch(&format!("PRAGMA user_version = {}", m.version))?;
                Ok(())
            })();
            if let Err(e) = result {
                return Err(StoreError::MigrationFailed {
                    version: m.version,
                    error: e.to_string(),
                });
            }
            current = m.version;
        }

        if current > 0 {
            let stored_meta: Option<String> = tx
                .query_row(
                    "SELECT value FROM runtime_meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let migrated = current != user_version;
            match stored_meta {
                Some(v) => {
                    if v != current.to_string() {
                        if migrated {
                            // The migration transaction advances runtime_meta
                            // together with PRAGMA user_version.
                            meta_set_in(&tx, "schema_version", &current.to_string())?;
                        } else {
                            return Err(StoreError::Corrupt(format!(
                                "runtime_meta.schema_version {v} does not match schema version {current}"
                            )));
                        }
                    }
                }
                None => {
                    meta_set_in(&tx, "schema_version", &current.to_string())?;
                }
            }
            ensure_meta(&tx, "runtime_id", &uuid_v4())?;
            ensure_meta(&tx, "created_at_ms", &now_ms().to_string())?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM runtime_meta WHERE key=?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        meta_set_in(&self.conn, key, value)
    }

    /// Runs `f` in a `BEGIN IMMEDIATE` transaction and appends the returned
    /// events atomically before committing. Any error rolls everything back.
    pub fn write_tx<T>(
        &mut self,
        actor: Actor,
        now_ms: i64,
        f: impl FnOnce(&Transaction<'_>) -> Result<(T, Vec<NewEvent>), StoreError>,
    ) -> Result<T, StoreError> {
        self.write_tx_with_events(actor, now_ms, f).map(|(value, _)| value)
    }

    /// Like [`Store::write_tx`], but also returns the committed event records
    /// (with assigned sequence numbers) for post-commit broadcast. On any error
    /// the transaction is rolled back and no records are returned.
    pub fn write_tx_with_events<T>(
        &mut self,
        actor: Actor,
        now_ms: i64,
        f: impl FnOnce(&Transaction<'_>) -> Result<(T, Vec<NewEvent>), StoreError>,
    ) -> Result<(T, Vec<EventRecord>), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (value, events) = f(&tx)?;
        let mut records = Vec::with_capacity(events.len());
        for ev in &events {
            let (seq, event_id) = insert_event_with_id(&tx, &actor, now_ms, ev)?;
            records.push(EventRecord {
                seq,
                event_id,
                occurred_at_ms: now_ms,
                kind: ev.kind.clone(),
                payload: ev.payload.clone(),
            });
        }
        tx.commit()?;
        Ok((value, records))
    }

    pub fn event_seqs(&self) -> Result<Vec<u64>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq FROM events ORDER BY seq ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let seq = row?;
            out.push(
                u64::try_from(seq)
                    .map_err(|_| StoreError::Corrupt(format!("negative event seq {seq}")))?,
            );
        }
        Ok(out)
    }

    pub fn events_after(
        &self,
        seq: u64,
        kinds: Option<&[String]>,
        limit: usize,
    ) -> Result<Vec<EventRecord>, StoreError> {
        let seq_i = i64::try_from(seq)
            .map_err(|_| StoreError::Invalid(format!("event seq out of range: {seq}")))?;
        let limit_i = i64::try_from(limit)
            .map_err(|_| StoreError::Invalid(format!("event limit out of range: {limit}")))?;
        let mut sql = String::from(
            "SELECT seq, event_id, occurred_at_ms, kind, payload_json FROM events WHERE seq > ?1",
        );
        let mut values: Vec<SqlValue> = vec![SqlValue::Integer(seq_i)];
        if let Some(kinds) = kinds {
            if !kinds.is_empty() {
                sql.push_str(" AND (");
                for (i, kind) in kinds.iter().enumerate() {
                    if i > 0 {
                        sql.push_str(" OR ");
                    }
                    let len_idx = values.len() + 1;
                    let pat_idx = len_idx + 1;
                    sql.push_str(&format!("substr(kind, 1, length(?{len_idx})) = ?{pat_idx}"));
                    values.push(SqlValue::Text(kind.clone()));
                    values.push(SqlValue::Text(kind.clone()));
                }
                sql.push(')');
            }
        }
        values.push(SqlValue::Integer(limit_i));
        sql.push_str(&format!(" ORDER BY seq ASC LIMIT ?{}", values.len()));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, event_id, occurred_at_ms, kind, payload_json) = row?;
            let seq = u64::try_from(seq)
                .map_err(|_| StoreError::Corrupt(format!("negative event seq {seq}")))?;
            let payload: serde_json::Value = serde_json::from_str(&payload_json)
                .map_err(|e| StoreError::Corrupt(format!("invalid payload for seq {seq}: {e}")))?;
            out.push(EventRecord {
                seq,
                event_id,
                occurred_at_ms,
                kind,
                payload,
            });
        }
        Ok(out)
    }

    pub fn last_event_seq(&self) -> Result<u64, StoreError> {
        let seq: i64 =
            self.conn
                .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
        u64::try_from(seq).map_err(|_| StoreError::Corrupt(format!("negative event seq {seq}")))
    }
}

/// Sets a `runtime_meta` key inside the given transaction.
pub fn meta_set_tx(tx: &Transaction<'_>, key: &str, value: &str) -> Result<(), StoreError> {
    meta_set_in(tx, key, value)
}

fn meta_set_in(conn: &Connection, key: &str, value: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO runtime_meta(key,value) VALUES(?1,?2) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn ensure_meta(conn: &Connection, key: &str, value: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO runtime_meta(key,value) VALUES(?1,?2)",
        params![key, value],
    )?;
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

fn configure_write_connection(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF;\n\
         PRAGMA synchronous=FULL;\n\
         PRAGMA foreign_keys=ON;\n\
         PRAGMA wal_autocheckpoint=1000;",
    )?;
    let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Invalid(format!(
            "failed to enable WAL journal mode (got {mode:?})"
        )));
    }
    Ok(())
}
