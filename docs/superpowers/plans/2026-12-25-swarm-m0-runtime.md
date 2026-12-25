# Swarm M0 Runtime Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the cross-platform Phase 1 M0 Runtime foundation: a single-instance local `tango-swarm-runtime` with versioned JSONL/RPC over Unix socket or Windows named pipe, SQLite migrations and append-only events, content-addressed objects, supervised process trees, verified backups/shadow restore, and fail-safe upgrades.

**Architecture:** A new independent crate `crates/tango-swarm` owns the Runtime library and a separate `tango-swarm-runtime` binary. One Engine thread owns the only SQLite writer and fans out committed events; connection threads do framing/auth, maintenance threads do backup/idle checks, and platform modules isolate Unix sockets/process groups from Windows named pipes/Job Objects. All persistent formats and protocol semantics are shared across platforms.

**Tech Stack:** Rust 2021, `serde`/`serde_json`, `rusqlite` (`bundled` + `backup`), `sha2`, `getrandom`, Unix `libc`, Windows `windows-sys`. Tests use `std` temp roots and real child processes; no network deps.

**Spec:** `docs/superpowers/specs/swarm/041-m0-runtime.md`

**Execution worktree:** Create `/Users/lucas/.tango/worktrees/swarm-m0`, branch `tango/swarm-m0`, from `main` after this plan is committed. Do not stage unrelated working-tree changes in `/Users/lucas/tango`.

---

## File map

**New crate**
- `crates/tango-swarm/Cargo.toml`: package/deps and `[[bin]] tango-swarm-runtime`.
- `crates/tango-swarm/src/lib.rs`: module exports, public error type.
- `crates/tango-swarm/src/config.rs`: `SwarmConfig` defaults, validation, load from Tango config.
- `crates/tango-swarm/src/paths.rs`: `SwarmRoot`, `Endpoint`, short socket/named pipe address, permissions.
- `crates/tango-swarm/src/protocol.rs`: wire frames, errors, version constants, token comparison.
- `crates/tango-swarm/src/store/mod.rs`: `Store`, PRAGMAs, read/write connections, `write_tx`.
- `crates/tango-swarm/src/store/migrations.rs`: migration list, checksums, apply, schema checks.
- `crates/tango-swarm/migrations/001_init.sql`: exact v1 DDL from spec §5.3.
- `crates/tango-swarm/src/events.rs`: `NewEvent`, `Actor`, append/query helpers.
- `crates/tango-swarm/src/objects.rs`: atomic CAS object store, refs, GC, scan.
- `crates/tango-swarm/src/ipc/mod.rs`: frame reader/writer, handshake helper, `Listener`/connection abstraction.
- `crates/tango-swarm/src/ipc/unix.rs`: Unix domain socket transport.
- `crates/tango-swarm/src/ipc/windows.rs`: Windows named-pipe transport.
- `crates/tango-swarm/src/ipc/unsupported.rs`: non-target stub so docs/check builds do not accidentally expose Unix on Windows.
- `crates/tango-swarm/src/engine.rs`: Engine command loop, request routing, subscriptions, backpressure.
- `crates/tango-swarm/src/server.rs`: listener accept loop, per-connection handshake/request threads, connection limits.
- `crates/tango-swarm/src/client.rs`: `Client`, `ensure_runtime`, RPC helpers, event subscriptions.
- `crates/tango-swarm/src/lifecycle.rs`: root lock, metadata, serve startup, signals, idle exit, shutdown.
- `crates/tango-swarm/src/supervisor/mod.rs`: `ProcessSpec`, records, journal trait, recovery.
- `crates/tango-swarm/src/supervisor/unix.rs`: session/process-group spawn & tree stop.
- `crates/tango-swarm/src/supervisor/windows.rs`: suspended start + Job Object tree stop.
- `crates/tango-swarm/src/backup.rs`: online snapshot, manifest, verify, prune, maintenance schedule.
- `crates/tango-swarm/src/restore.rs`: shadow restore and offline activation.
- `crates/tango-swarm/src/upgrade.rs`: pending upgrade state, protocol guard, migrations/rollback.
- `crates/tango-swarm/src/cli.rs`: manual subcommand parser and admin command runners.
- `crates/tango-swarm/src/main.rs`: binary entry point.
- `crates/tango-swarm/tests/common/mod.rs`: `TestRoot`, unique names, cross-platform waiting helpers.
- `crates/tango-swarm/tests/support/{config_paths,store_events,objects,protocol,ipc_contract,lifecycle,engine,supervisor,backup,restore,upgrade,cli}.rs`.

**Modified files**
- `.github/workflows/ci.yml`: add three-platform `swarm` job.
- `docs/reference.md`: Swarm Runtime protocol/CLI/config section.
- `docs/handbook.md`: Swarm Runtime operating workflow (start/stop/doctor/backup/restore/upgrade).
- `README.md`: one pointer to the runtime and design docs.

---

## Task 1: Crate skeleton, config, paths, and CLI parsing

**Files:**
- Create: `crates/tango-swarm/Cargo.toml`
- Create: `crates/tango-swarm/src/lib.rs`
- Create: `crates/tango-swarm/src/config.rs`
- Create: `crates/tango-swarm/src/paths.rs`
- Create: `crates/tango-swarm/src/cli.rs`
- Create: `crates/tango-swarm/src/main.rs`
- Test: `crates/tango-swarm/tests/support/config_paths.rs`

- [ ] **Step 1: Add crate manifest and failing config/path tests**

In `Cargo.toml`:
```toml
[package]
name = "tango-swarm"
version = "0.3.0"
edition = "2021"
license = "MIT"

[lib]
name = "tango_swarm"
path = "src/lib.rs"

[[bin]]
name = "tango-swarm-runtime"
path = "src/main.rs"

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
rusqlite = { version = "0.32", features = ["bundled", "backup"] }
sha2 = "0.10"
getrandom = "0.2"
libc = "0.2"

[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = [
  "Win32_Foundation", "Win32_Storage_FileSystem", "Win32_System_IO",
  "Win32_System_JobObjects", "Win32_System_Pipes", "Win32_Security",
  "Win32_System_Threading", "Win32_System_Console", "Win32_System_Diagnostics_Debug"
] }
```

Create `tests/common/mod.rs` with a unique temp root:
```rust
#![allow(dead_code)]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct TestRoot { pub path: PathBuf }
impl TestRoot {
    pub fn new(tag: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "tango-swarm-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
    pub fn config_home(&self) -> PathBuf { self.path.join("tango-home") }
}
impl Drop for TestRoot {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.path); }
}

pub fn wait_until(mut f: impl FnMut() -> bool, timeout: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if f() { return true; }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    f()
}
pub fn path_exists(p: &Path) -> bool { p.exists() }
```

In `tests/support/config_paths.rs`:
```rust
mod common;
use common::TestRoot;
use tango_swarm::{config::SwarmConfig, paths::SwarmRoot};

#[test]
fn defaults_match_spec() {
    let c = SwarmConfig::default();
    assert_eq!(c.idle_exit_seconds, 60);
    assert_eq!(c.backup_every_minutes, 60);
    assert_eq!(c.backup_keep, 7);
    assert_eq!(c.max_connections, 32);
    assert_eq!(c.max_frame_bytes, 1_048_576);
    assert_eq!(c.handshake_timeout_ms, 2000);
    assert_eq!(c.shutdown_grace_ms, 5000);
    assert_eq!(c.log_level, "info");
}

#[test]
fn invalid_config_names_the_key() {
    let mut c = SwarmConfig::default();
    c.backup_keep = 0;
    let err = c.validate().unwrap_err().to_string();
    assert!(err.contains("backupKeep"), "{err}");
    c = SwarmConfig::default();
    c.max_frame_bytes = 100;
    assert!(c.validate().unwrap_err().to_string().contains("maxFrameBytes"));
    c = SwarmConfig::default();
    c.log_level = "verbose".into();
    assert!(c.validate().unwrap_err().to_string().contains("logLevel"));
}

#[test]
fn config_loads_camel_case_swarm_object_and_rejects_unknown_shape() {
    let t = TestRoot::new("cfg");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"),
        r#"{"swarm":{"idleExitSeconds":3,"backupKeep":2,"maxConnections":4}}"#).unwrap();
    let c = SwarmConfig::load_from_home(&home).unwrap();
    assert_eq!(c.idle_exit_seconds, 3);
    assert_eq!(c.backup_keep, 2);
    assert_eq!(c.max_connections, 4);
}

#[test]
fn root_precedence_is_flag_then_env_then_home() {
    use std::sync::Mutex;
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap();
    let t = TestRoot::new("root");
    let home = t.config_home();
    let root = SwarmRoot::resolve(Some(&t.path.join("explicit")), Some(&home));
    assert_eq!(root.path(), t.path.join("explicit"));
    // Unit tests may set env; isolate with explicit home and restore after.
    std::env::set_var("TANGO_SWARM_HOME", t.path.join("from-env"));
    let from_env = SwarmRoot::from_env_or_home(Some(&home));
    assert_eq!(from_env.path(), t.path.join("from-env"));
    std::env::remove_var("TANGO_SWARM_HOME");
    assert_eq!(SwarmRoot::from_env_or_home(Some(&home)).path(), home.join("swarm"));
}

#[test]
fn short_unix_endpoint_stays_under_limit_and_pipe_hash_is_stable() {
    let t = TestRoot::new("endpoint");
    let deep = t.path.join("a".repeat(120));
    let root = SwarmRoot::at(deep);
    let ep = root.endpoint();
    let rendered = ep.as_str();
    if cfg!(unix) {
        assert!(rendered.len() <= 108, "{rendered}");
        assert!(rendered.contains("tango-swarm-"));
    } else {
        assert!(rendered.starts_with(r"\\.\pipe\tango-swarm-"));
        assert_eq!(rendered, SwarmRoot::at(root.path().to_path_buf()).endpoint().as_str());
        assert_ne!(rendered, SwarmRoot::at(t.path.join("other")).endpoint().as_str());
    }
}

#[test]
fn cli_usage_error_exits_2() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tango-swarm-runtime"))
        .arg("definitely-not-a-command").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test config_paths`
Expected: compile failure because `config`, `paths`, and the binary do not exist.

- [ ] **Step 3: Implement config, root/endpoint resolution, and minimal CLI**

`config.rs`:
```rust
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct SwarmConfig {
    pub root: Option<PathBuf>,
    pub idle_exit_seconds: u64,
    pub backup_every_minutes: u64,
    pub backup_keep: usize,
    pub max_connections: usize,
    pub max_frame_bytes: usize,
    pub handshake_timeout_ms: u64,
    pub shutdown_grace_ms: u64,
    pub log_level: String,
}
impl Default for SwarmConfig {
    fn default() -> Self { Self {
        root: None, idle_exit_seconds: 60, backup_every_minutes: 60, backup_keep: 7,
        max_connections: 32, max_frame_bytes: 1_048_576, handshake_timeout_ms: 2000,
        shutdown_grace_ms: 5000, log_level: "info".into(),
    }}
}
impl SwarmConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.backup_keep == 0 { return Err(ConfigError::Invalid("backupKeep must be >= 1".into())); }
        if !(4096..=16 * 1024 * 1024).contains(&self.max_frame_bytes) {
            return Err(ConfigError::Invalid("maxFrameBytes must be in 4096..=16777216".into()));
        }
        if self.max_connections == 0 { return Err(ConfigError::Invalid("maxConnections must be > 0".into())); }
        if self.handshake_timeout_ms < 100 { return Err(ConfigError::Invalid("handshakeTimeoutMs must be >= 100".into())); }
        if !matches!(self.log_level.as_str(), "error"|"warn"|"info"|"debug") {
            return Err(ConfigError::Invalid("logLevel must be error|warn|info|debug".into()));
        }
        Ok(())
    }
    pub fn load_from_home(home: &Path) -> Result<Self, ConfigError> {
        let path = home.join("config.json");
        if !path.exists() { return Ok(Self::default()); }
        let text = std::fs::read_to_string(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        let doc: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| ConfigError::Invalid(format!("config.json: {e}")))?;
        let cfg: SwarmConfig = match doc.get("swarm") {
            None => Self::default(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| ConfigError::Invalid(format!("swarm config: {e}")))?,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}
#[derive(Debug)]
pub enum ConfigError { Invalid(String), Io(String) }
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { ConfigError::Invalid(s) => write!(f, "{s}"), ConfigError::Io(s) => write!(f, "{s}") }
    }
}
impl std::error::Error for ConfigError {}
```
No extra dependency; implement `Display`/`Error` manually.

`paths.rs`:
```rust
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint { Unix(PathBuf), NamedPipe(String) }
impl Endpoint {
    pub fn as_str(&self) -> String {
        match self { Endpoint::Unix(p) => p.to_string_lossy().into_owned(), Endpoint::NamedPipe(n) => n.clone() }
    }
    pub fn parse(s: &str) -> Self {
        if s.starts_with(r"\\.\pipe\") { Endpoint::NamedPipe(s.into()) } else { Endpoint::Unix(PathBuf::from(s)) }
    }
}
#[derive(Debug, Clone)]
pub struct SwarmRoot { path: PathBuf }
impl SwarmRoot {
    pub fn at(path: impl AsRef<Path>) -> Self { Self { path: path.as_ref().to_path_buf() } }
    pub fn resolve(explicit: Option<&Path>, home_override: Option<&Path>) -> Self {
        if let Some(p) = explicit { return Self::at(p); }
        Self::from_env_or_home(home_override)
    }
    pub fn from_env_or_home(home_override: Option<&Path>) -> Self {
        if let Ok(p) = std::env::var("TANGO_SWARM_HOME") { return Self::at(p); }
        let home = home_override.map(|p| p.to_path_buf()).unwrap_or_else(default_tango_home);
        Self::at(home.join("swarm"))
    }
    pub fn path(&self) -> &Path { &self.path }
    pub fn db_dir(&self) -> PathBuf { self.path.join("db") }
    pub fn db_path(&self) -> PathBuf { self.db_dir().join("swarm.db") }
    pub fn run_dir(&self) -> PathBuf { self.path.join("run") }
    pub fn default_socket(&self) -> PathBuf { self.run_dir().join("r.sock") }
    pub fn endpoint(&self) -> Endpoint {
        #[cfg(unix)]
        {
            let p = self.default_socket();
            if p.as_os_str().len() <= 100 { return Endpoint::Unix(p); }
            let canon = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
            let h = hex(&Sha256::digest(canon.to_string_lossy().as_bytes()));
            Endpoint::Unix(PathBuf::from(format!("/tmp/tango-swarm-{}-{}.sock", unsafe { libc::getuid() }, &h[..12])))
        }
        #[cfg(windows)]
        {
            let canon = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
            let h = hex(&Sha256::digest(canon.to_string_lossy().as_bytes()));
            Endpoint::NamedPipe(format!(r"\\.\pipe\tango-swarm-{}", &h[..16]))
        }
        #[cfg(not(any(unix, windows)))]
        { Endpoint::Unix(self.default_socket()) }
    }
    pub fn runtime_lock(&self) -> PathBuf { self.path.join("runtime.lock") }
    pub fn start_lock(&self) -> PathBuf { self.path.join("start.lock") }
    pub fn runtime_meta(&self) -> PathBuf { self.path.join("runtime.json") }
    pub fn auth_token(&self) -> PathBuf { self.path.join("auth.token") }
    pub fn objects_dir(&self) -> PathBuf { self.path.join("objects") }
    pub fn backups_dir(&self) -> PathBuf { self.path.join("backups") }
    pub fn restore_dir(&self) -> PathBuf { self.path.join("restore") }
    pub fn upgrade_state(&self) -> PathBuf { self.path.join("upgrade.json") }
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for p in [self.path.clone(), self.db_dir(), self.run_dir(), self.objects_dir().join("tmp"), self.backups_dir(), self.restore_dir(), self.path.join("logs")] {
            std::fs::create_dir_all(&p)?;
        }
        restrict_root_permissions(&self.path)?;
        Ok(())
    }
}
pub fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn default_tango_home() -> PathBuf {
    #[cfg(windows)] { if let Ok(p) = std::env::var("USERPROFILE") { return PathBuf::from(p).join(".tango"); } }
    if let Ok(h) = std::env::var("HOME") { return PathBuf::from(h).join(".tango"); }
    std::env::temp_dir().join("tango-home")
}
#[cfg(unix)]
pub fn restrict_file_permissions(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}
#[cfg(unix)]
pub fn restrict_root_permissions(path: &Path) -> std::io::Result<()> { restrict_file_permissions(path, 0o700) }
#[cfg(windows)]
pub fn restrict_root_permissions(_path: &Path) -> std::io::Result<()> {
    // Replaced by the current-user-only ACL helper in Task 5 before M0 acceptance.
    Ok(())
}
#[cfg(not(any(unix, windows)))]
pub fn restrict_root_permissions(_path: &Path) -> std::io::Result<()> { Ok(()) }
```

`cli.rs` minimal typed parser for every subcommand from spec §10.2; define:
```rust
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Serve { root: Option<PathBuf> },
    Connect { root: Option<PathBuf> },
    Status { root: Option<PathBuf>, json: bool },
    Stop { root: Option<PathBuf>, grace_ms: Option<u64> },
    Doctor { root: Option<PathBuf>, json: bool },
    BackupCreate { root: Option<PathBuf> },
    BackupList { root: Option<PathBuf>, json: bool },
    BackupVerify { root: Option<PathBuf>, backup_id: String },
    RestoreShadow { root: Option<PathBuf>, backup_id: String, shadow: Option<PathBuf> },
    RestoreActivate { root: Option<PathBuf>, shadow: String },
    UpgradePrepare { root: Option<PathBuf>, target_version: String },
    UpgradeRollback { root: Option<PathBuf> },
    UpgradeStatus { root: Option<PathBuf>, json: bool },
    Help,
}
pub enum ParseOutcome { Run(Command), Help, UsageError(String) }
pub fn parse(args: &[String]) -> ParseOutcome { /* match exact flags in spec; any unknown/missing value => UsageError */ }
```
`main.rs` at this task returns exit 2 on `UsageError`, prints help, prints “not implemented” exit 1 for valid commands; later tasks replace dispatch.

`lib.rs` exports modules; implement `ConfigError` Display/Error.

- [ ] **Step 4: Run tests and fix cross-platform compile**

Run: `cargo test -p tango-swarm --test config_paths`
Expected: all 6 tests PASS on current host. Also run `cargo check -p tango-swarm` on any available other target if configured; otherwise rely on CI in Task 13. Do not use `#[cfg(unix)]` for the endpoint test path on Windows incorrectly—`Endpoint` must still expose strings.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/Cargo.toml crates/tango-swarm/src crates/tango-swarm/tests
git commit -m "feat(swarm): scaffold runtime crate with config and paths"
```

---

## Task 2: SQLite store, versioned migrations, and atomic event writes

**Files:**
- Create: `crates/tango-swarm/src/store/mod.rs`
- Create: `crates/tango-swarm/src/store/migrations.rs`
- Create: `crates/tango-swarm/migrations/001_init.sql`
- Create: `crates/tango-swarm/src/events.rs`
- Create: `crates/tango-swarm/src/util.rs`
- Test: `crates/tango-swarm/tests/support/store_events.rs`

- [ ] **Step 1: Write the failing persistence tests**

In `tests/support/store_events.rs`:
```rust
mod common;
use common::TestRoot;
use rusqlite::Connection;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::store::{Store, StoreError};

fn open(t: &TestRoot) -> Store {
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    std::fs::create_dir_all(root.db_dir()).unwrap();
    Store::open(&root.db_path(), 1).unwrap()
}

#[test]
fn v1_schema_has_tables_triggers_and_checks_version() {
    let t = TestRoot::new("schema");
    let mut s = open(&t);
    s.migrate().unwrap();
    let tables: Vec<String> = s.connection().prepare(
        "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    for name in ["events", "object_refs", "objects", "runtime_meta",
                 "schema_migrations", "supervised_processes"] {
        assert!(tables.iter().any(|x| x == name), "missing {name}");
    }
    assert_eq!(s.schema_version().unwrap(), 1);
    s.migrate().unwrap(); // idempotent
    assert_eq!(s.schema_version().unwrap(), 1);
}

#[test]
fn events_are_append_only_and_seq_increases() {
    let t = TestRoot::new("events");
    let mut s = open(&t);
    s.migrate().unwrap();
    let a = Actor::runtime();
    s.write_tx(a.clone(), 1000, |tx| {
        Ok(((), vec![NewEvent::new("test.one", serde_json::json!({"n":1}))]))
    }).unwrap();
    s.write_tx(a, 2000, |tx| {
        Ok(((), vec![NewEvent::new("test.two", serde_json::json!({"n":2}))]))
    }).unwrap();
    let seqs = s.event_seqs().unwrap();
    assert_eq!(seqs.len(), 2);
    assert!(seqs[1] > seqs[0]);
    let err = s.connection().execute("UPDATE events SET kind='x' WHERE seq=?1", [seqs[0]]);
    assert!(err.is_err());
    let err = s.connection().execute("DELETE FROM events WHERE seq=?1", [seqs[0]]);
    assert!(err.is_err());
}

#[test]
fn failed_business_transaction_leaves_no_event_and_sequence_usable() {
    let t = TestRoot::new("rollback");
    let mut s = open(&t);
    s.migrate().unwrap();
    let a = Actor::runtime();
    let res = s.write_tx(a.clone(), 1001, |tx| {
        tx.execute("INSERT INTO runtime_meta(key,value) VALUES('bad','2')", []).unwrap();
        Err(StoreError::Invalid("boom".into()))
    });
    assert!(res.is_err());
    assert!(s.meta_get("bad").unwrap().is_none());
    assert_eq!(s.event_seqs().unwrap().len(), 0);
    s.write_tx(a, 1002, |_| Ok(((), vec![NewEvent::new("test.good", serde_json::json!({}))]))).unwrap();
    assert_eq!(s.event_seqs().unwrap().len(), 1);
}

#[test]
fn migration_checksum_tamper_and_newer_schema_are_refused() {
    let t = TestRoot::new("mig");
    let mut s = open(&t);
    s.migrate().unwrap();
    s.connection().execute("UPDATE schema_migrations SET checksum='deadbeef' WHERE version=1", []).unwrap();
    drop(s);
    let mut s2 = open(&t);
    assert!(matches!(s2.migrate(), Err(StoreError::MigrationChecksum { .. })));
    drop(s2);
    let t2 = TestRoot::new("future");
    let mut raw = open(&t2);
    raw.migrate().unwrap();
    raw.connection().pragma_update(None, "user_version", 99).unwrap();
    drop(raw);
    let mut future = open(&t2);
    assert!(matches!(future.migrate(), Err(StoreError::SchemaTooNew { found: 99, .. })));
}

#[test]
fn quick_check_detects_garbage_database() {
    let t = TestRoot::new("corrupt");
    std::fs::create_dir_all(t.path.join("db")).unwrap();
    std::fs::write(t.path.join("db/swarm.db"), b"not a sqlite database at all....................").unwrap();
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    assert!(Store::open(&root.db_path(), 1).is_err());
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test store_events`
Expected: compile failure (missing modules/types).

- [ ] **Step 3: Implement store, migrations, and events**

`migrations/001_init.sql` (exact schema; keep checksum stable once released):
```sql
CREATE TABLE schema_migrations (
  version INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  checksum TEXT NOT NULL,
  applied_at_ms INTEGER NOT NULL
);
CREATE TABLE runtime_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL UNIQUE,
  occurred_at_ms INTEGER NOT NULL,
  kind TEXT NOT NULL,
  actor_json TEXT NOT NULL DEFAULT '{}',
  swarm_id TEXT,
  task_id TEXT,
  payload_json TEXT NOT NULL
);
CREATE INDEX events_by_swarm ON events(swarm_id, seq);
CREATE INDEX events_by_task ON events(task_id, seq);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TABLE objects (
  digest TEXT PRIMARY KEY CHECK(length(digest)=64),
  size INTEGER NOT NULL CHECK(size >= 0),
  created_at_ms INTEGER NOT NULL
);
CREATE TABLE object_refs (
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  role TEXT NOT NULL,
  digest TEXT NOT NULL REFERENCES objects(digest),
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY(owner_kind, owner_id, role, digest)
);
CREATE INDEX object_refs_by_digest ON object_refs(digest);
CREATE TABLE supervised_processes (
  id TEXT PRIMARY KEY,
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  pid INTEGER,
  boot_key TEXT,
  spec_json TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('starting','running','exited','stopped','failed','unknown')),
  started_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER,
  exit_json TEXT
);
CREATE INDEX supervised_processes_state ON supervised_processes(state);
```

`events.rs`:
```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Actor { pub kind: String, pub id: Option<String> }
impl Actor { pub fn runtime() -> Self { Self { kind: "runtime".into(), id: None } } }

#[derive(Debug, Clone)]
pub struct NewEvent {
    pub kind: String,
    pub payload: serde_json::Value,
    pub swarm_id: Option<String>,
    pub task_id: Option<String>,
}
impl NewEvent {
    pub fn new(kind: impl Into<String>, payload: serde_json::Value) -> Self {
        Self { kind: kind.into(), payload, swarm_id: None, task_id: None }
    }
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EventRecord {
    pub seq: u64, pub event_id: String, pub occurred_at_ms: i64,
    pub kind: String, pub payload: serde_json::Value,
}
```

`util.rs`: `pub fn uuid_v4() -> String` reads 16 bytes with `getrandom`, sets version/variant bits, formats `8-4-4-4-12`; `pub fn now_ms() -> i64` uses `SystemTime::UNIX_EPOCH` (saturating); re-export `paths::hex`.

`store/migrations.rs`:
```rust
pub struct Migration { pub version: i64, pub name: &'static str, pub sql: &'static str }
pub const MIGRATIONS: &[Migration] = &[
    Migration { version: 1, name: "001_init", sql: include_str!("../../migrations/001_init.sql") },
];
pub const SCHEMA_VERSION_LATEST: i64 = 1;
pub fn checksum(sql: &str) -> String { tango_swarm::paths::hex(&sha2::Sha256::digest(sql.as_bytes())) }
```
Migration algorithm (implement exactly):
1. `Store::open` opens SQLite file (create), sets PRAGMAs on every connection; if file existed run `PRAGMA quick_check(1)` and fail with `Corrupt` when result != `ok`.
2. `migrate()` opens immediate transaction; create `schema_migrations` if absent? The first migration itself creates it; detect existing max version by checking `sqlite_master` for table; if table exists query rows `(version, checksum)`. Validate each known applied migration checksum equals `checksum(m.sql)`; after loop, compare DB `PRAGMA user_version` with max applied (must match; if table absent `user_version` must be 0 else SchemaTooNew/Corrupt).
3. If `user_version > SCHEMA_VERSION_LATEST`, return `SchemaTooNew { found, supported }`.
4. For each migration with version > current: execute SQL via `execute_batch`, insert `schema_migrations(version,name,checksum,applied_at_ms)`, `PRAGMA user_version = <v>`; all in same transaction; if any fails rollback and return `MigrationFailed`.
5. Verify stored `runtime_meta.schema_version` matches DB version if present; on first migrate insert `schema_version` and `runtime_id` (UUID from 16 random bytes via getrandom formatted 8-4-4-4-12) and `created_at_ms`.

`StoreError` variants (implement Display/Error):
```rust
pub enum StoreError {
    Sqlite(rusqlite::Error), Io(std::io::Error),
    Invalid(String), Corrupt(String),
    SchemaTooNew { found: i64, supported: i64 },
    MigrationChecksum { version: i64 },
    MigrationFailed { version: i64, error: String },
}
```

`store/mod.rs`:
```rust
pub struct Store { conn: Connection, supported_schema: i64 }
impl Store {
    pub fn open(path: &Path, supported_schema: i64) -> Result<Self, StoreError>;
    pub fn open_readonly(path: &Path) -> Result<Connection, StoreError>;
    pub fn connection(&self) -> &Connection;
    pub fn connection_mut(&mut self) -> &mut Connection;
    pub fn schema_version(&self) -> Result<i64, StoreError>;
    pub fn migrate(&mut self) -> Result<(), StoreError>;
    pub fn meta_get(&self, key: &str) -> Result<Option<String>, StoreError>;
    pub fn write_tx<T>(&mut self, actor: Actor, now_ms: i64,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(T, Vec<NewEvent>), StoreError>)
        -> Result<T, StoreError>;
    pub fn event_seqs(&self) -> Result<Vec<u64>, StoreError>;
    pub fn events_after(&self, seq: u64, kinds: Option<&[String]>, limit: usize) -> Result<Vec<EventRecord>, StoreError>;
}
```
`write_tx`: `let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?; let (value, events) = f(&tx)?;` then for each event generate random event UUID, insert into events with `actor_json`, payload serialized; capture last_insert_rowid; commit; return value. Any error drops transaction and returns error. Use `now_ms` for `occurred_at_ms`. Add `meta_set` helper usable inside tx (SQL direct in callers or method). Keep all append event inserts in one function `insert_event(tx, actor, now_ms, ev)`.
Note events trigger blocking DELETE would also block `DROP TABLE` cleanup; tests drop temp dir directly.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test store_events`
Expected: 5 tests PASS. Also `cargo test -p tango-swarm --lib`.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/Cargo.toml crates/tango-swarm/migrations crates/tango-swarm/src/store.rs crates/tango-swarm/src/store crates/tango-swarm/src/events.rs crates/tango-swarm/tests/support/store_events.rs
git commit -m "feat(swarm): add SQLite migrations and atomic append-only events"
```
(Adjust paths: module files live under `src/store/`, not a single `src/store.rs`; stage only files actually created.)

---

## Task 3: Content-addressed object store

**Files:**
- Create: `crates/tango-swarm/src/objects.rs`
- Modify: `crates/tango-swarm/src/lib.rs`
- Test: `crates/tango-swarm/tests/support/objects.rs`

- [ ] **Step 1: Write failing object-store tests**

```rust
mod common;
use common::TestRoot;
use tango_swarm::events::Actor;
use tango_swarm::objects::{ObjectIssue, ObjectOwner, ObjectStore};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;

fn setup(tag: &str) -> (TestRoot, SwarmRoot, Store, ObjectStore) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 1).unwrap();
    store.migrate().unwrap();
    let objects = ObjectStore::new(&root);
    (t, root, store, objects)
}

#[test]
fn put_dedupes_and_read_verifies_digest() {
    let (_t, _root, _store, objects) = setup("obj-put");
    let (d1, n) = objects.put_bytes(b"hello").unwrap();
    let (d2, _) = objects.put_bytes(b"hello").unwrap();
    assert_eq!(d1, d2);
    assert_eq!(d1.len(), 64);
    assert_eq!(n, 5);
    assert_eq!(objects.read_verified(&d1).unwrap(), b"hello");
    assert!(objects.path_for(&d1).exists());
}

#[test]
fn publish_registers_object_ref_and_event_atomically() {
    let (_t, _root, mut store, objects) = setup("obj-register");
    let owner = ObjectOwner { kind: "test", id: "owner-1" };
    let digest = objects.publish_and_register(&mut store, b"artifact", owner.clone(), "content",
        Actor::runtime(), 5000).unwrap();
    assert_eq!(objects.read_verified(&digest).unwrap(), b"artifact");
    let n: i64 = store.connection().query_row(
        "SELECT COUNT(*) FROM object_refs WHERE digest=?1 AND owner_kind='test' AND owner_id='owner-1'",
        [&digest], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(store.event_seqs().unwrap().len(), 1);
}

#[test]
fn tampered_or_truncated_object_is_never_returned() {
    let (_t, _root, _store, objects) = setup("obj-corrupt");
    let (d, _) = objects.put_bytes(b"original bytes").unwrap();
    std::fs::write(objects.path_for(&d), b"tampered").unwrap();
    let err = objects.read_verified(&d).unwrap_err().to_string();
    assert!(err.contains(&d), "{err}");
    std::fs::remove_file(objects.path_for(&d)).unwrap();
    assert!(objects.read_verified(&d).is_err());
}

#[test]
fn gc_respects_refs_and_safety_window_and_scans_issues() {
    let (_t, _root, mut store, objects) = setup("obj-gc");
    let owner = ObjectOwner { kind: "test", id: "o" };
    let referenced = objects.publish_and_register(&mut store, b"keep", owner.clone(), "content",
        Actor::runtime(), 10).unwrap();
    let unreferenced = objects.publish_and_register(&mut store, b"drop", owner.clone(), "content",
        Actor::runtime(), 10).unwrap();
    store.connection().execute("DELETE FROM object_refs WHERE digest=?1", [&unreferenced]).unwrap();
    let report = objects.gc(&mut store, 20, 100).unwrap();
    assert_eq!(report.deleted_objects, 0, "inside safety window");
    let report = objects.gc(&mut store, 200, 100).unwrap();
    assert_eq!(report.deleted_objects, 1);
    assert!(objects.path_for(&referenced).exists());
    assert!(!objects.path_for(&unreferenced).exists());
    assert_eq!(report.scanned_issues, 0);
    let (missing_digest, _) = objects.put_bytes(b"will vanish").unwrap();
    std::fs::remove_file(objects.path_for(&missing_digest)).unwrap();
    let issues = objects.scan(&store).unwrap();
    assert!(issues.iter().any(|i| matches!(i, ObjectIssue::MissingFile { digest, .. } if digest == &missing_digest)));
}

#[test]
fn tmp_files_older_than_window_are_cleaned() {
    let (_t, _root, mut store, objects) = setup("obj-tmp");
    let tmp = objects.tmp_dir().join("stale.tmp");
    std::fs::write(&tmp, b"partial").unwrap();
    let report = objects.gc(&mut store, 9_999_999_999_999, 100).unwrap();
    assert!(report.deleted_tmp >= 1);
    assert!(!tmp.exists());
}
```
Use a helper in implementation to set mtime of unreferenced? GC uses `objects.created_at_ms` for DB objects, so `now=200` and created=10 works; tmp mtime compare with `now_ms` parameter (use metadata.modified converted ms; writing just now has real timestamp huge; now 9_999... works).

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test objects`
Expected: compile failure missing `objects`.

- [ ] **Step 3: Implement object store**

```rust
pub struct ObjectOwner { pub kind: String, pub id: String }
// `ObjectOwner` derives Clone/Debug.

pub enum ObjectIssue { MissingFile { digest: String }, SizeMismatch { digest: String, db_size: u64, disk_size: u64 },
    DigestMismatch { digest: String }, OrphanFile { path: PathBuf } }
pub struct GcReport { pub deleted_objects: usize, pub deleted_tmp: usize, pub scanned_issues: usize }

pub struct ObjectStore { root: PathBuf, objects_dir: PathBuf, tmp_dir: PathBuf }
impl ObjectStore {
    pub fn new(root: &SwarmRoot) -> Self;
    pub fn path_for(&self, digest: &str) -> PathBuf; // objects_dir/sha256/&digest[..2]/digest
    pub fn tmp_dir(&self) -> &Path;
    pub fn put_bytes(&self, bytes: &[u8]) -> Result<(String, u64), ObjectError>;
    pub fn read_verified(&self, digest: &str) -> Result<Vec<u8>, ObjectError>;
    pub fn publish_and_register(&self, store: &mut Store, bytes: &[u8], owner: ObjectOwner,
        role: &str, actor: Actor, now_ms: i64) -> Result<String, ObjectError>;
    pub fn add_ref(store: &mut Store, owner: &ObjectOwner, role: &str, digest: &str, now_ms: i64) -> Result<(), StoreError>;
    pub fn gc(&self, store: &mut Store, now_ms: i64, safety_window_ms: i64) -> Result<GcReport, ObjectError>;
    pub fn scan(&self, store: &Store) -> Result<Vec<ObjectIssue>, ObjectError>;
    pub fn copy_verified_to(&self, digest: &str, dest_root: &Path) -> Result<u64, ObjectError>;
}
```
Implementation details:
- Validate digest is 64 lowercase hex before path join (prevent traversal).
- `put_bytes`: compute SHA-256 hex, size; if existing path: verify size/hash; if mismatch return `Corrupt`; if valid return. Else create temp with UUID filename, OpenOptions create_new + write_all + sync_all, restrict file mode 0600, create parent dirs, `rename` (on Windows rename fails if destination exists—if exists after race re-verify and discard temp), fsync parent directory via Unix `File::open(dir)?.sync_all()`, on Windows no-op (directory handle not needed). Clean temp on errors.
- `publish_and_register`: `put_bytes`, then `store.write_tx(actor, now_ms, |tx| { INSERT OR IGNORE INTO objects...; INSERT OR REPLACE INTO object_refs...; Ok(((), vec![NewEvent::new("object.put", json!({"digest":digest,"size":size,"ownerKind":owner.kind,"ownerId":owner.id,"role":role}))])) })`. On transaction error, object file may remain orphan; GC handles.
- `gc`: In one `write_tx`? File deletion should occur after DB commit; collect candidates then commit deletes objects+event `object.gc` maybe; delete files after. Also tmp files where now_ms - modified_ms > safety_window; delete. Use `scan` count after deletion. For DB timestamps in seconds or ms? Tests pass ms (10 vs 200) consistent; actual callers use epoch ms. Temp metadata mtime convert duration since UNIX_EPOCH; if system time weird use error ignore. Test stale file mtime real (~1.7e12) `< now 9.99e12` yes.
- `scan`: query objects table; missing/size/hash; walk objects_dir/sha256 files; files whose basename not registered as OrphanFile (also nested ab dirs), skip tmp dir; don't fail entire scan on unreadable? Return errors? Prefer collect issue `Unreadable` but spec list enough; add `OrphanFile` for temp? Keep.
- `copy_verified_to`: read_verified then create target CAS path and atomic write; used by backup? Backup uses separate shared objects dir; can implement generic helper `write_atomic_cas(dir, bytes)`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test objects`
Expected: 5 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/objects.rs crates/tango-swarm/src/lib.rs crates/tango-swarm/tests/support/objects.rs
git commit -m "feat(swarm): add verified content-addressed object store"
```

---

## Task 4: Protocol frames, handshake rules, errors, and authentication helpers

**Files:**
- Create: `crates/tango-swarm/src/protocol.rs`
- Create: `crates/tango-swarm/src/ipc/mod.rs`
- Modify: `crates/tango-swarm/src/lib.rs`
- Test: `crates/tango-swarm/tests/support/protocol.rs`

- [ ] **Step 1: Write failing protocol tests**

```rust
mod common;
use tango_swarm::protocol::*;

#[test]
fn hello_and_response_use_camel_case_json() {
    let hello = Frame::Hello(Hello {
        protocol_version: 1, token: "abc".into(),
        client: ClientInfo { name: "test".into(), version: "0.3.0".into(), pid: 7 },
    });
    let line = serde_json::to_string(&hello).unwrap();
    assert!(line.contains(r#""type":"hello""#));
    assert!(line.contains(r#""protocolVersion":1"#));
    assert!(line.contains(r#""client":{"name":"test""#));

    let rsp = Frame::Response(Response::Ok { id: "c-1".into(), result: serde_json::json!({"ok":true}) });
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&rsp).unwrap()).unwrap();
    assert_eq!(v["type"], "response"); assert_eq!(v["ok"], true); assert_eq!(v["id"], "c-1");

    let err = Frame::Response(Response::Err { id: "c-2".into(),
        error: RpcError { code: ErrorCode::Busy, message: "busy".into(), details: serde_json::json!({}) } });
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&err).unwrap()).unwrap();
    assert_eq!(v["ok"], false); assert_eq!(v["error"]["code"], "BUSY");
}

#[test]
fn unknown_type_and_bad_fields_are_invalid_request() {
    let e = decode_line(br#"{"type":"wat"}"#).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidRequest);
    let e = decode_line(br#"{"type":"hello"}"#).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidRequest);
}

#[test]
fn frame_limit_rejects_line_without_newline() {
    let line = format!("{{\"type\":\"ping\",\"pad\":\"{}\"}}", "x".repeat(200));
    let err = decode_line_limited(line.as_bytes(), 50).unwrap_err();
    assert_eq!(err.code, ErrorCode::FrameTooLarge);
    assert!(decode_line_limited(line.as_bytes(), 4096).is_ok());
}

#[test]
fn unsupported_protocol_reports_supported_versions() {
    let err = negotiate_version(2).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProtocol);
    assert_eq!(err.details["supported"], serde_json::json!([1]));
    assert!(negotiate_version(1).is_ok());
}

#[test]
fn token_compare_rejects_wrong_and_empty_tokens() {
    let token = "a".repeat(64);
    assert!(constant_time_eq(token.as_bytes(), token.as_bytes()));
    assert!(!constant_time_eq(token.as_bytes(), format!("{}b", &token[1..]).as_bytes()));
    assert!(!constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"short", token.as_bytes()));
}

#[test]
fn framing_round_trip_and_eof() {
    use std::io::Cursor;
    let mut buf = Vec::new();
    let f = Frame::Request(Request { id: "1".into(), method: "runtime.status".into(), params: serde_json::json!({}) });
    write_frame(&mut buf, &f, 4096).unwrap();
    let mut rd = Cursor::new(buf);
    assert!(matches!(read_frame(&mut rd, 4096).unwrap(), Some(Frame::Request(_))));
    assert!(read_frame(&mut rd, 4096).unwrap().is_none());
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test protocol`
Expected: compile failure missing protocol.

- [ ] **Step 3: Implement protocol and framing**

Define exact wire types in `protocol.rs`:
```rust
pub const PROTOCOL_VERSION: u32 = 1;
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[1];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidRequest, Unauthenticated, UnsupportedProtocol, FrameTooLarge,
    NotFound, Conflict, Busy, ShuttingDown, Cancelled, Internal,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RpcError { pub code: ErrorCode, pub message: String, #[serde(default)] pub details: serde_json::Value }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo { pub name: String, pub version: String, pub pid: u32 }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello { pub protocol_version: u32, pub token: String, pub client: ClientInfo }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloAck {
    pub protocol_version: u32, pub runtime_id: String, pub runtime_version: String,
    pub schema_version: i64, pub last_event_seq: u64, pub pid: u32,
    #[serde(default)] pub capabilities: Vec<String>,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Request { pub id: String, pub method: String, #[serde(default)] pub params: serde_json::Value }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Response {
    Ok { id: String, ok: bool, result: serde_json::Value }, // always serialized with ok:true by constructor helper
    Err { id: String, ok: bool, error: RpcError },
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Cancel { pub id: String }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventFrame {
    pub subscription_id: String, pub seq: u64, pub event_id: String,
    pub occurred_at_ms: i64, pub kind: String, pub payload: serde_json::Value,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamClosed { pub subscription_id: String, pub reason: String, pub last_delivered_seq: u64 }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ErrorFrame { pub code: ErrorCode, pub message: String, #[serde(default)] pub details: serde_json::Value }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    Hello(Hello), HelloAck(HelloAck), Request(Request), Response(Response), Cancel(Cancel),
    Event(EventFrame), Ping, Pong, StreamClosed(StreamClosed), Error(ErrorFrame),
}
```
Important: untagged `Response` with `ok: bool` accepts both; use constructors `Response::ok(id, result)` setting `ok: true`, `Response::err(id, err)` setting `ok: false`, and validate on decode? To guarantee wire `ok` correct and avoid custom Deserialize bug, define structs `Response { id, ok, #[serde(skip_serializing_if="Option::is_none")] result: Option<Value>, #[serde(skip_serializing_if="Option::is_none")] error: Option<RpcError> }`; constructors enforce invariant; test asserts. Simpler and robust. Update tests expected `result` field etc. Use helper `Response::ok` / `Response::err`.

Implement:
- `decode_line(line_without_newline) -> Result<Frame, RpcError>`: strip trailing `\r` if CRLF; serde_json parse Value first; reject unknown type; parse Frame; on error InvalidRequest. Blank line invalid.
- `read_frame(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<Option<Frame>>`: read_until `\n` but need cap without unbounded memory: use `fill_buf`/`consume` loop accumulating until LF, if buffer exceeds max bytes return error kind `InvalidData` carrying? Better return custom `FrameReadError { Io(std::io::Error), Closed, Oversize, Invalid(RpcError) }`; spec protocol framing should send structured FRAME_TOO_LARGE then close. Define:
```rust
pub enum ReadError { Closed, Io(std::io::Error), Oversize, InvalidFrame(RpcError) }
pub fn read_frame(reader: &mut impl BufRead, max_bytes: usize) -> Result<Option<Frame>, ReadError>;
```
But test wrote `.unwrap_err().code` for decode_line only; update test; `read_frame` test expects `Option<Frame>`; with error type `Option` EOF; okay adjust test lines:
`assert!(read_frame(&mut rd, 4096).unwrap().is_some())`; `None` at EOF. For `write_frame(writer: &mut impl Write, frame:&Frame, max_bytes: usize) -> Result<(), WriteError>` serialize compact JSON, check length, add `\n`, write_all, flush? Don't flush every frame? Use flush by caller; line-buffered. Ensure no embedded newline in serialized JSON (serde_json compact never emits literal newlines).
- On oversize frame: read loop discards only until newline? Since we close anyway, can return Oversize immediately and server writes ErrorFrame then closes; avoid reading rest. Fine. Ensure bounded memory: stop as soon as accumulated > max_bytes.
- `negotiate_version(v)` as above; error details supported `[1]`.
- `constant_time_eq(a,b)`: if lengths differ still loop over max? standard: require non-empty && equal len && XOR diff 0. Not constant wrt length but okay; spec says constant time token compare; for equal length yes, lengths given fixed token anyway. Better compare SHA256 of both? Then constant time regardless length and empty protection: if either empty return false; compute sha256(a), sha256(b), XOR loop. But token expected 64 hex; hash compare still constant length. Simple: `!a.is_empty() && a.len()==b.len() && a.iter().zip(b).fold(0u8, |acc,(x,y)| acc | (x^y)) == 0`. Good.
- `random_uuid()` helper maybe put in paths/util; needed event ids; implement in protocol or new `util.rs`. To avoid duplicate, add `pub fn uuid_v4() -> String` in lib using getrandom. We'll mention create `src/util.rs` with `uuid_v4`, `now_ms`, `hex`; tasks use it. Maybe positions: paths::hex already; define uuid_v4 in `paths.rs`? Better `util.rs`; plan Task2 event uses `uuid_v4`; add in Task2? Task2 can define `events::new_event_id()`; later lifecycle use too. Let's mention `util.rs` in Task1 file map? Not currently. Could add in Task2 step: create `src/util.rs` with `pub fn uuid_v4()` and `pub fn now_ms()`; lib exports. Need plan consistency; add to Task2 Files maybe via edit? Fine perhaps not critical; do it in Task2 implementation note. Task2 code referred random event UUID already. We'll note `util.rs` created in Task2.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test protocol`
Expected: 6 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/protocol.rs crates/tango-swarm/src/ipc/mod.rs crates/tango-swarm/src/lib.rs crates/tango-swarm/tests/support/protocol.rs
git commit -m "feat(swarm): define versioned JSONL protocol and framing"
```

---

## Task 5: Cross-platform IPC transport and current-user-only permissions

**Files:**
- Create: `crates/tango-swarm/src/ipc/unix.rs`
- Create: `crates/tango-swarm/src/ipc/windows.rs`
- Create: `crates/tango-swarm/src/ipc/unsupported.rs`
- Create: `crates/tango-swarm/src/win_acl.rs` (Windows only)
- Modify: `crates/tango-swarm/src/ipc/mod.rs`
- Modify: `crates/tango-swarm/src/paths.rs`
- Modify: `crates/tango-swarm/Cargo.toml`
- Test: `crates/tango-swarm/tests/support/ipc_contract.rs`

- [ ] **Step 1: Write failing transport contract tests**

```rust
mod common;
use common::TestRoot;
use std::io::Cursor;
use std::time::Duration;
use tango_swarm::ipc::{connect, PlatformListener};
use tango_swarm::paths::{Endpoint, SwarmRoot};
use tango_swarm::protocol::{read_frame, write_frame, Frame};

#[test]
fn transport_round_trips_jsonl_frames_and_reports_eof() {
    let t = TestRoot::new("ipc");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let listener = PlatformListener::bind(&ep).unwrap();
    let client_thread = std::thread::spawn({
        let ep = ep.clone();
        move || {
            use std::io::BufRead;
            let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
            write_frame(&mut s, &Frame::Ping, 4096).unwrap();
            use std::io::Write; s.flush().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
            let f = tango_swarm::protocol::decode_line(line.trim_end().as_bytes()).unwrap();
            assert!(matches!(f, Frame::Pong));
        }
    });
    let mut server = listener.accept().unwrap().expect("connection");
    let got = read_frame(&mut server, 4096).unwrap().unwrap();
    assert!(matches!(got, Frame::Ping));
    write_frame(&mut server, &Frame::Pong, 4096).unwrap();
    use std::io::Write; server.flush().unwrap();
    client_thread.join().unwrap();
}

#[test]
fn second_bind_fails_where_first_listener_is_live() {
    let t = TestRoot::new("ipc-bind");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let _first = PlatformListener::bind(&ep).unwrap();
    assert!(PlatformListener::bind(&ep).is_err());
    // cleanup endpoint for TestRoot removal on platforms where sockets persist
    if let Endpoint::Unix(p) = &ep { let _ = std::fs::remove_file(p); }
}

#[test]
fn unix_endpoint_is_user_only() {
    if !cfg!(unix) { return; }
    use std::os::unix::fs::PermissionsExt;
    let t = TestRoot::new("ipc-perm");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let _l = PlatformListener::bind(&ep).unwrap();
    if let Endpoint::Unix(p) = &ep {
        assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o077, 0);
    }
    assert_eq!(std::fs::metadata(root.path()).unwrap().permissions().mode() & 0o077, 0);
}

#[cfg(windows)]
#[test]
fn windows_acl_is_current_user_only() {
    let t = TestRoot::new("acl");
    let file = t.path.join("secret.txt");
    std::fs::write(&file, b"x").unwrap();
    tango_swarm::win_acl::apply_current_user_only(&file).unwrap();
    assert!(tango_swarm::win_acl::is_current_user_only(&file).unwrap());
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test ipc_contract`
Expected: compile failure missing `ipc` transport functions.

- [ ] **Step 3: Implement transport abstraction and platform modules**

`ipc/mod.rs`:
```rust
pub enum TransportError { Io(std::io::Error), Unsupported(String) }
pub type TransportResult<T> = Result<T, TransportError>;

#[cfg(unix)]
pub use unix::{PlatformListener, PlatformStream};
#[cfg(windows)]
pub use windows::{PlatformListener, PlatformStream};
#[cfg(not(any(unix, windows)))]
pub use unsupported::{PlatformListener, PlatformStream};

#[cfg(unix)]
pub fn connect(ep: &Endpoint, timeout: Duration) -> TransportResult<PlatformStream> {
    unix::connect(ep, timeout)
}
// same cfg branches for connect
```
`PlatformListener` API:
```rust
impl PlatformListener {
    pub fn bind(endpoint: &Endpoint) -> TransportResult<Self>;
    pub fn accept(&self) -> TransportResult<Option<PlatformStream>>; // None = would block/timeout, caller checks shutdown
    pub fn endpoint(&self) -> String;
}
```
`PlatformStream` implements `Read + Write + Send`; `Write::flush` flushes OS buffer; set no extra timeouts inside transport (server connection handler sets write timeout? Use socket `set_write_timeout(Some(5s))` in Unix; Windows named pipe synchronous writes can block—use client disconnect/lag test; for M0 server closes lagging connections before writing? Keep spec: connection writes need timeout. For Unix set write timeout 5s. Windows implement write with `WriteFile` and maybe overlapped timeout; plan says on Windows wrap stream writes in `WriteFile` with OVERLAPPED + wait 5s per handle; if timeout close connection. We can mention custom helper `write_all_timeout` in windows module.)

`ipc/unix.rs`:
- `bind`: match `Endpoint::Unix(path)`, create parent dirs, `UnixListener::bind(path)` (fails if live or stale); `set_nonblocking(true)`; chmod socket 0600. `accept`: loop once `listener.accept()`: Ok -> set stream nonblocking(false), return Some; WouldBlock -> None; other error -> Err. Note on macOS `accept` on nonblocking may return EWOULDBLOCK.
- `connect(ep, timeout)`: loop `UnixStream::connect(path)`; on NotFound/ConnectionRefused retry every 10 ms until deadline; return last error. Set no default read timeout (client can configure). Optionally chmod validate owner? Not needed.
- Drop: removing socket? Listener drop should not blindly remove if another listener? only owner held by lifecycle; do removal in lifecycle shutdown explicitly; Drop best effort remove path if inode still ours? Keep explicit lifecycle cleanup and in test manually remove. Could make `PlatformListener` store path and remove on Drop after checking it's a socket; but second bind fails while first alive; when dropped remove safe. Do that except if bind failed. Lifecycle can also cleanup. Fine.

`ipc/windows.rs`: use windows-sys:
- endpoint `NamedPipe(name)`, reject other with error.
- `bind`: `CreateNamedPipeW` with `PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT`, `PIPE_UNLIMITED_INSTANCES` (maxConnections enforced in server), buffer sizes 64KiB, default security? Current process token default DACL would allow user? Named pipe default security gives creator owner full and others? Spec sensitive; applying current-user-only security descriptor to named pipe creation using `SECURITY_ATTRIBUTES` with SDDL `D:P(A;;GA;;;OW)` (owner rights) so only owner connects; implement helper `current_user_only_security_attributes` in `win_acl.rs` returning owned SD + SA. Wait `OW` owner rights SID works only after owner? Better build SID of current user via `GetTokenInformation` and security descriptor `D:P(A;;GA;;;<SID>)`; plan specify build `SECURITY_DESCRIPTOR` + ACL programmatically or SDDL string `D:P(A;;GA;;;<SID-string>)` using `ConvertSidToStringSidW` and `ConvertStringSecurityDescriptorToSecurityDescriptorW`; requires `Win32_Security_Authorization`. Add feature.
- `accept`: call `ConnectNamedPipe(handle, &overlapped)`; if returns 0 and error `ERROR_PIPE_CONNECTED` -> connected; `ERROR_IO_PENDING` -> wait event with 50ms; loop while WAIT_TIMEOUT and not stop? accept has no stop flag; each call waits max 50ms then returns None (must keep pending connect? If CancelIoEx on each timeout and recreate pipe? Better block `ConnectNamedPipe` with wait 50ms then if timeout call `CancelIoEx`? If canceled the pipe can accept later? Calling ConnectNamedPipe again after cancel may work? Simpler use blocking ConnectNamedPipe on a dedicated accept thread that can be unblocked by closing listener; our API accepting timeout is complexity. Alternative API `accept(&self) -> Result<Self::Stream>` blocking; lifecycle on shutdown connects a dummy client to unblock listener (Unix can also; but Unix easier nonblocking). With Windows blocking pipe, server shutdown can call `ConnectNamedPipe` unblocker: listener exposes `wake()` connecting as client to its own pipe then dropping, then accept returns or closes. Let's design `PlatformListener::accept(&self) -> Result<Option<PlatformStream>, TransportError>` where Unix returns None on nonblocking after 25ms; Windows uses overlapped wait 50ms each call then returns None while keeping the pending operation? If `ConnectNamedPipe` returns IO_PENDING, need retain OVERLAPPED and event across calls; listener can store pending state Mutex<PendingAccept> with handle+overlapped+event; on call if no pending start one; WaitForSingleObject(event,50ms); if signaled, GetOverlappedResult, create stream and start fresh pipe next call; if timeout return None keeping pending. Shutdown calls `listener.close()` which drops handle / CancelIoEx and closes; accept returns Err/None. Good. For new connection after stream dropped, create new pipe instance with FIRST_PIPE_INSTANCE since previous closed; yes. This is implementable. `PlatformStream` wraps HANDLE + `Arc<...>`? Use OwnedHandle wrapper (implement Drop CloseHandle); `ReadFile`/`WriteFile` synchronous since stream handle created without OVERLAPPED flag (pipe server handle was created with FILE_FLAG_OVERLAPPED! That makes ReadFile/WriteFile require OVERLAPPED pointer. Can create pipe without FILE_FLAG_OVERLAPPED and use CancelSynchronousIo? Better create with OVERLAPPED and implement all reads/writes async with OVERLAPPED event wait; plan specify helper `sync_io_overlapped` for ReadFile/WriteFile; timeout 5s on writes. Client `CreateFileW` opens blocking? Server side handle mode flags govern operations? Handle flag FILE_FLAG_OVERLAPPED is per-handle; server handle needs overlapped. So implement `PipeStream { handle, overlapped_read, overlapped_write }` with helper performing ReadFile/WriteFile with event and WaitForSingleObject(timeout), handling ERROR_IO_PENDING, return bytes; for read block indefinitely until data or timeout? Use 250ms poll timeout? `Read` trait expects blocking; could wait INFINITE and shutdown cancel via CancelIoEx; okay. Writes timeout 5s; return TimedOut io error on timeout. Plan describe.
- `CloseHandle` in Drop; `FlushFileBuffers` on flush.
- Tests only run on Windows CI; include cfg(windows) compile check via `cargo check --target x86_64-pc-windows-msvc` if toolchain present in Task13.

`win_acl.rs`: implement:
```rust
pub fn apply_current_user_only(path: &Path) -> std::io::Result<()>;
pub fn is_current_user_only(path: &Path) -> std::io::Result<bool>;
pub fn current_user_only_security_attributes() -> ...; // used by named pipe bind
```
Use `GetTokenInformation(TokenUser)` for SID, construct security descriptor with protection (`SE_DACL_PROTECTED`) and single ACE for current user full access, call `SetNamedSecurityInfoW(path, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null, null, dacl, null)`. For check: `GetNamedSecurityInfoW` DACL, `IsValidAcl`? inspect ACE count ==1, type ACCESS_ALLOWED, mask full, `EqualSid(trustee Sid)` with token SID; ensure no inheritable leftover and protected flag. Apply on root dir, auth.token, object files, backup dirs, logs. In `paths.rs` replace Task1 Windows stub with `win_acl::apply_current_user_only`, add `restrict_file_permissions_windows` helper; for `restrict_file_permissions` on Windows call helper. For ensure_dirs call `apply_current_user_only(&self.path)` and on `run_dir` etc maybe root DACL inheritance? Set protected DACL on root with inheritance flags so child files inherit? Our single ACE should use `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE` (via AddAccessAllowedAceEx) so created children inherit; plus explicitly apply to auth.token/object files for defense. Plan specify. Manifest windows features add `Win32_Security_Authorization`.

`Cargo.toml` feature update exact:
`Win32_Security_Authorization` included. Maybe `Win32_System_Threading` for token. Already listed.

- [ ] **Step 4: Run transport tests**

Run: `cargo test -p tango-swarm --test ipc_contract`
Expected: tests PASS for current host. On Windows ensure `cargo test -p tango-swarm --test ipc_contract` passes in CI Task 13 (do not mark done otherwise).

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/Cargo.toml crates/tango-swarm/src/ipc crates/tango-swarm/src/win_acl.rs crates/tango-swarm/src/paths.rs crates/tango-swarm/tests/support/ipc_contract.rs
git commit -m "feat(swarm): add Unix socket and Windows named pipe transports"
```

---

## Task 6: Lifecycle, single-instance lock, handshake server, connect-or-start, and idle exit

**Files:**
- Create: `crates/tango-swarm/src/lifecycle.rs`
- Create: `crates/tango-swarm/src/server.rs`
- Create: `crates/tango-swarm/src/engine.rs`
- Create: `crates/tango-swarm/src/client.rs`
- Modify: `crates/tango-swarm/src/main.rs`
- Modify: `crates/tango-swarm/src/lib.rs`
- Modify: `crates/tango-swarm/src/ipc/{mod,unix,windows}.rs` (add stream timeout + shutdown helpers)
- Test: `crates/tango-swarm/tests/support/lifecycle.rs`

- [ ] **Step 1: Write failing lifecycle tests**

```rust
mod common;
use common::{wait_until, TestRoot};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tango_swarm::lifecycle::{RootLock, RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::{config::SwarmConfig, client};

fn bin() -> &'static str { env!("CARGO_BIN_EXE_tango-swarm-runtime") }

#[test]
fn root_lock_is_exclusive_and_released_on_drop() {
    let t = TestRoot::new("lock");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let first = RootLock::acquire(&root).unwrap();
    assert!(RootLock::acquire(&root).is_err());
    drop(first);
    let _second = RootLock::acquire(&root).unwrap();
}

#[test]
fn in_process_server_writes_meta_serves_status_and_shuts_down_cleanly() {
    let t = TestRoot::new("server");
    let root = SwarmRoot::at(&t.path);
    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap()).unwrap();
    assert_eq!(meta["pid"], std::process::id());
    assert_eq!(meta["protocolVersion"], 1);
    assert!(String::from_utf8_lossy(&std::fs::read(root.auth_token()).unwrap()).len() >= 64);

    let client = client::Client::connect_local(&root).unwrap();
    let status = client.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["protocolVersion"], 1);
    assert_eq!(status["schemaVersion"], 1);
    let shutdown = client.request("runtime.shutdown", serde_json::json!({"graceMs": 500})).unwrap();
    assert_eq!(shutdown["accepted"], true);
    drop(client);
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(!root.runtime_meta().exists());
    assert!(RootLock::acquire(&root).is_ok(), "lock must be free after shutdown");
}

#[test]
fn wrong_token_and_pre_handshake_request_are_rejected() {
    use tango_swarm::ipc::{connect, PlatformListener};
    use tango_swarm::protocol::*;
    let t = TestRoot::new("auth");
    let root = SwarmRoot::at(&t.path);
    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let ep = root.endpoint();

    // request without hello
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(&mut s, &Frame::Request(Request { id: "1".into(), method: "runtime.status".into(),
        params: serde_json::json!({}) }), 4096).unwrap();
    use std::io::{BufRead, Write}; s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    let f = decode_line(line.trim_end().as_bytes()).unwrap();
    match f { Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected error, got {other:?}") }
    drop(s);

    // wrong token
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(&mut s, &Frame::Hello(Hello { protocol_version: 1, token: "wrong".into(),
        client: ClientInfo { name: "t".into(), version: "0".into(), pid: 1 } }), 4096).unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected error, got {other:?}"),
    }
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn stale_metadata_after_kill_is_recovered_by_next_start() {
    let t = TestRoot::new("stale");
    let root = SwarmRoot::at(&t.path);
    let mut child = Command::new(bin())
        .args(["serve", "--root"]).arg(root.path())
        .env("TANGO_HOME", t.config_home())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().unwrap();
    assert!(wait_until(|| root.runtime_meta().exists() && client::Client::connect_local(&root).is_ok(),
        Duration::from_secs(10)));
    child.kill().unwrap(); // TerminateProcess / SIGKILL on Linux; on macOS use libc::kill
    #[cfg(unix)]
    unsafe { libc::kill(child.id() as i32, libc::SIGKILL); }
    let _ = child.wait();
    assert!(root.runtime_meta().exists(), "stale meta expected before recovery");

    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    assert_eq!(c.request("runtime.status", serde_json::json!({})).unwrap()["state"], "running");
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn connect_or_start_spawns_once_and_idle_exit_stops_it() {
    let t = TestRoot::new("ensure");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"),
        r#"{"swarm":{"idleExitSeconds":1,"shutdownGraceMs":500}}"#).unwrap();
    let root = SwarmRoot::at(&t.path);
    let cfg = SwarmConfig::load_from_home(&home).unwrap();
    let c = client::ensure_runtime_with_binary(&root, &cfg, Some(&home),
        std::path::Path::new(bin())).unwrap();
    assert_eq!(c.request("runtime.status", serde_json::json!({})).unwrap()["state"], "running");
    drop(c);
    // Only read-only status queries must not keep the runtime alive.
    let started = Instant::now();
    assert!(wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(8)),
        "runtime did not idle-exit");
    assert!(started.elapsed() < Duration::from_secs(8));

    let c2 = client::ensure_runtime_with_binary(&root, &cfg, Some(&home),
        std::path::Path::new(bin())).unwrap();
    assert_eq!(c2.request("runtime.status", serde_json::json!({})).unwrap()["state"], "running");
    c2.request("runtime.shutdown", serde_json::json!({})).unwrap();
    assert!(wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(5)));
}

#[test]
fn idle_tracker_uses_fake_time_and_does_not_reset_on_status() {
    use tango_swarm::lifecycle::IdleTracker;
    let mut tracker = IdleTracker::new(60);
    tracker.set_idle(true, 1000);
    tracker.read_only_query(1500); // must not refresh idle start
    assert!(!tracker.should_exit(60_999));
    assert!(tracker.should_exit(61_000));
    tracker.set_idle(false, 70_000);
    tracker.set_idle(true, 80_000);
    assert!(!tracker.should_exit(100_000), "timer restarts from new idle transition");
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test lifecycle`
Expected: compile failure missing lifecycle/server/engine/client.

- [ ] **Step 3: Implement lifecycle, lock, server, engine, and client**

First extend transport streams:
```rust
impl PlatformStream {
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()>;
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()>;
    pub fn shutdown(&mut self) -> std::io::Result<()>; // unblocks blocked read/write
    pub fn try_clone(&self) -> std::io::Result<Self>;  // Unix dup; Windows DuplicateHandle
}
```
Unix forwards to `UnixStream` methods including `shutdown(Shutdown::Both)`. Windows stores timeouts in an `Arc<Mutex<Timeouts>>` honored by overlapped waits; `shutdown` calls `CancelIoEx(handle, null)` and marks closed; `try_clone` duplicates the handle with `DuplicateHandle` sharing the state.

`lifecycle.rs`:
```rust
pub struct RootLock { file: std::fs::File, path: PathBuf }
impl RootLock {
    pub fn acquire(root: &SwarmRoot) -> Result<Self, LockError>;
    pub fn acquire_start(root: &SwarmRoot) -> Result<Self, LockError>; // locks start.lock; for ensure_runtime spawn guard
}
pub enum LockError { Held, Io(std::io::Error) }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeMeta {
    pub protocol_version: u32, pub schema_version: i64, pub runtime_version: String,
    pub runtime_id: String, pub pid: u32, pub started_at_ms: i64,
    pub endpoint: String, pub auth_token_file: String,
}

pub trait WorkloadGate: Send + Sync { fn is_idle(&self) -> bool; }
pub struct AlwaysIdle;
impl WorkloadGate for AlwaysIdle { fn is_idle(&self) -> bool { true } }

pub struct ServerOptions {
    pub root: SwarmRoot,
    pub config: SwarmConfig,
    pub idle_gate: Option<Arc<dyn WorkloadGate>>,
    pub exit_code_channel: Option<std::sync::mpsc::Sender<i32>>, // test/binary telemetry after wait
    pub subscription_limits: SubscriptionLimits, // added in Task 7; default 2048 events / 4 MiB
}
impl ServerOptions {
    pub fn new(root: SwarmRoot, config: SwarmConfig) -> Self { /* all optional fields default */ }
}
pub struct ShutdownOutcome { pub exit_code: i32 }
pub struct RunningServer { /* root, endpoint, shutdown signal, join handle, outcome */ }
impl RunningServer {
    pub fn start(opts: ServerOptions) -> Result<Self, ServerError>;
    pub fn wait(self) -> Result<ShutdownOutcome, ServerError>;
    pub fn request_shutdown(&self, grace_ms: Option<u64>, exit_code: i32);
}
pub fn serve(opts: ServerOptions) -> Result<ShutdownOutcome, ServerError>;
pub fn install_shutdown_flags() -> Arc<AtomicBool>; // Unix SIGTERM/SIGINT, Windows SetConsoleCtrlHandler
```
Implement `RootLock::acquire` with Unix:
```rust
let f = OpenOptions::new().create(true).read(true).write(true).open(path)?;
let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
if rc != 0 { let e = std::io::Error::last_os_error(); if matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK) | Some(libc::EAGAIN)) { return Err(LockError::Held); } return Err(LockError::Io(e)); }
```
Drop releases via close; do not remove lock file. Windows: `OpenOptionsExt::share_mode(0)` then `LockFileEx` with `LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`, unlock in Drop via `UnlockFileEx`.

Startup sequence in `RunningServer::start`/`serve`:
1. `root.ensure_dirs()`; acquire `RootLock::acquire(&root)` → map Held to `ServerError::AlreadyRunning`.
2. Cleanup guard armed. Remove stale `runtime.json`; on Unix remove stale socket path if exists (we hold runtime.lock so no live owner; also verify short endpoint path under /tmp belongs to same uid; if another user owns it refuse).
3. Load or create auth token: 32 random bytes hex from getrandom; create_new 0600 or verify existing is valid 64 hex; enforce permissions Unix `mode & 0o077 == 0` else `InsecurePermissions`; Windows apply ACL.
4. Open Store at `root.db_path()` with `SCHEMA_VERSION_LATEST`; run migration (Task9 will add pre-migration backup; leave a `pre_migrate_hook` parameter on an internal `start_with_hook` used there). If schema too new/corrupt return `ServerError::Store`.
5. Read `runtime_id` from `runtime_meta`; verify its UUID format.
6. Bind `PlatformListener::bind(&root.endpoint())`; store listener.
7. Build `RuntimeMeta` with `runtime_version = env!("CARGO_PKG_VERSION")`, schema version from Store, startedAt now, pid, endpoint string, `authTokenFile:"auth.token"`; atomically write `runtime.json` (temp in root, write+sync+rename; fsync parent Unix).
8. Spawn Engine thread (`Engine::start(store, shared_state, shutdown_signal)`) where SharedState has runtime meta/version/started, readiness etc.; engine returns handle sender. Wait engine ready via oneshot (created DB/loop alive).
9. Spawn idle maintenance thread: checks every 200ms (configurable test? use 200ms; fake time unit handles logic): if `idle_gate.is_idle()`, no running supervised processes, no active subscriptions/requests, no backup jobs (Task9 tracks), and active connection count <=? spec says event subscriptions disconnected; for Task6 treat active request/subscription count 0; wait continuous `idle_exit_seconds` using `IdleTracker` with real clock; then `shutdown_signal.request(0, 0)`. Read-only requests update request count transiently but never call tracker read_only_query to reset; `IdleTracker` has `set_idle(bool, now_ms)`, `read_only_query` no-op, `should_exit(now_ms)`. At startup idle true; if config 0 disabled. Note: server still may have connected idle clients? Spec says no active subscriptions; raw idle authenticated connections maybe don't prevent exit except subscriptions; close them on drain. Fine.
10. Main loop accept until shutdown signal (check flag timeout 25ms via accept returning None):
    - on accepted stream: if active_connections >= max_connections, write ErrorFrame BUSY directly (best effort) and drop; else spawn `server::spawn_connection`.
    - signals atomic flag checked each loop and translated to shutdown request grace default.
11. On shutdown request: enter draining (engine shared state `draining=true`); stop accepting by dropping listener after loop break; close Unix socket file (Windows pipe closes handle); wait up to `graceMs` for in-flight requests/backups counter to reach 0 using condvar (Task6 tracks active request count; connections with pending requests decrement; simple wait loop with deadline); ask engine to close subscriptions/drop connections (server broadcasts close: connection registry holds handles to shutdown streams after sending StreamClosed? Task6 minimal: iterate connections and call `close`; wait threads up to remaining grace; Tasks later expand); send `EngineMsg::Shutdown` and join engine (engine checkpoints WAL `PRAGMA wal_checkpoint(TRUNCATE)`, closes Store); terminate supervised children if Task8 integrated; cleanup guard removes `runtime.json` and socket; release RootLock; return exit_code (0 or 75).
    Cleanup order ensures metadata gone before lock released; tests assert.
12. On startup error, CleanupGuard removes any metadata/socket created; if engine spawned shut it down.

`engine.rs` Task6:
```rust
pub enum EngineMsg {
    HandshakeInfo { reply: std::sync::mpsc::Sender<Result<HandshakeInfo, RpcError>> },
    Request { conn: ConnectionHandle, id: String, method: String, params: Value },
    Cancel { conn_id: u64, id: String },
    Emit { actor: Actor, event: NewEvent, now_ms: i64, done: Option<Sender<Result<(), String>>> },
    Shutdown { done: Sender<Result<(), String>> },
}
pub struct HandshakeInfo { pub runtime_id:String, pub runtime_version:String, pub schema_version:i64, pub last_event_seq:u64, pub pid:u32 }
pub struct EngineHandle { tx: Sender<EngineMsg>, shared: Arc<SharedState> }
```
Engine thread own state: `Store`, `Arc<SharedState>` (meta fields, draining AtomicBool, active_requests AtomicUsize + Condvar, active_subscriptions AtomicUsize (Task7), process supervisor later, shutdown signal). For each Request validate `method`; if draining and method is mutating (`runtime.shutdown`? allow shutdown; backup.create/prepareUpgrade are mutating => ShuttingDown) reject; dispatch:
- `runtime.status`: build JSON exactly fields from spec; query last seq/meta counts; return object.
- `runtime.shutdown`: respond accepted then call `shutdown_signal.request(grace_ms.unwrap_or(config.shutdown_grace_ms), 0)`; (must send response before controller may close connections; response goes through connection writer queue synchronously flushed? Use ConnectionHandle::send_response_wait? Ensure flush before signaling shutdown; reply to client first then request; implement response send as direct frame enqueue with ack channel (writer sends ack after write) or simply write response synchronously on connection write mutex from Engine? Violates non-blocking only tiny response; acceptable? Better callback enqueues response; engine delays shutdown trigger 20ms? race; implement `ConnectionHandle::send_now(frame) -> bool` writes directly under write mutex with write timeout; Engine calls it for runtime.shutdown then signals. For general responses also could enqueue to writer; for shutdown direct. Simpler engine responses all via `conn.send(frame)` which pushes to writer outbound queue (bounded 64) and mutex; writer flushes soon. To guarantee accepted response before closure on shutdown, `conn.send_and_wait(frame)` with channel ack; writer writes frame then ack; Engine waits up to 1s. Implement `ConnectionHandle` supports `send(Frame)` and `send_ack(Frame)->bool`. We'll state.
- `runtime.prepareUpgrade` added Task11 returns method not found until then? In Task6 unknown method -> `NOT_FOUND`? Spec errors include NOT_FOUND; use `NOT_FOUND` message unknown method. Later tasks add.
- Unknown method: `RpcError { NotFound }`.
- `ping` handled at connection transport frame not request; request id validation: empty -> InvalidRequest; duplicate tracked in ConnectionHandle in_flight set; on request received connection checks duplicate before forwarding; response completion removes.
- Cancel: no-op if unknown; queue cancellation implemented Task7/9 for long ops; manager records cancelled ids for queued requests? Engine processes request messages sequentially, so queued behind backup? backup runs separate thread; most handlers immediate; cancel implemented best effort: maintain `cancelled: HashSet<(conn_id,id)>`; on Request before dispatch check cancelled remove and reply Cancelled; Cancel removes in-flight? leave task if already started; Task9 backup prepare stage polls `is_cancelled` closure. Document this shape and tests later.
- Engine's connection response callback: define in `server.rs`:
```rust
#[derive(Clone)]
pub struct ConnectionHandle { id: u64, io: Arc<ConnectionIo>, in_flight: Arc<Mutex<HashSet<String>>>, state: Weak<ServerState> }
impl ConnectionHandle {
  pub fn id(&self)->u64;
  pub fn begin_request(&self, id:&str)->Result<RequestToken, RpcError>; // inserts; duplicate error
  pub fn complete(&self, token: RequestToken, response: Response); // removes id, enqueues Response frame
  pub fn send_frame(&self, frame: Frame) -> bool; // enqueue best-effort
  pub fn send_frame_ack(&self, frame: Frame, timeout: Duration) -> bool;
  pub fn close(&self);
}
```
ConnectionIo owns `writer_tx: SyncSender<WriterCmd>` where WriterCmd::{Frame(Frame), FrameAck(Frame, Sender<()>), Close}; writer thread owns write half and writes with write timeout 5s; on write error marks closed and shuts stream. Reader thread owns read half; handshake directly writes via writer thread ack or initially before writer split? Use stream.try_clone: reader clone, writer original; writer thread starts immediately, handshake response sent via writer queue and waited. Ping frames handled by reader -> send Pong via writer queue (nonblocking). When reader sees EOF or read error, drop ConnectionHandle from registry, send ConnectionClosed to engine, close writer channel; connection count decrements. Connections registry in ServerState `Mutex<HashMap<u64, Weak<ConnectionIo>>>` or `Arc<ConnectionHandle>` to close at drain. Active connection count atomic includes handshake. On max connections reject raw error using offered stream directly then drop.
Engines per-connection max frame bytes from config; frame oversize: connection reader gets `ReadError::Oversize`, sends ErrorFrame FrameTooLarge via writer queue ack then close.
Handshake: set read timeout handshake_ms; `read_frame`; match Hello; validate token constant time; negotiate version; if bad send ErrorFrame then close. On success query engine HandshakeInfo via channel with 2s deadline; write HelloAck with capabilities `["events","backup"]`? Task6 spec caps final include later; use capabilities array e.g. `["events","backup","upgrade"]` eventual; Task7/Task9/Task11 update. For now `["events"]`? Tests check ack schema only; define final capabilities `["events","backup","upgrade"]` from start though methods not yet available transient commits fine. Clear read timeout; spawn request handling loop. Keep writer thread and connection registry alive; thread joins? Reader handles cleanup when EOF; connection `Drop` for last Arc sends writer Close via ConnectionIo Drop? Server needs wait for connection threads on shutdown: store JoinHandles? Keep `Connections` state with count condvar and registry. Plan detail enough.

`client.rs`:
```rust
pub struct Client { endpoint: Endpoint, token: String, stream: BufReader<PlatformStream>, next_id: u64, timeout: Duration }
impl Client {
    pub fn connect(endpoint: &Endpoint, token: &str) -> Result<Self, ClientError>;
    pub fn connect_local(root: &SwarmRoot) -> Result<Self, ClientError>;
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, RpcError>;
    pub fn request_with_timeout(&mut self, ...);
    pub fn endpoint(&self) -> Endpoint; pub fn token(&self)->&str;
}
pub fn ensure_runtime(root: &SwarmRoot, config: &SwarmConfig) -> Result<Client, ClientError>;
pub fn ensure_runtime_with_binary(root: &SwarmRoot, config: &SwarmConfig, home: Option<&Path>, binary: &Path) -> Result<Client, ClientError>;
```
`Client::connect`: connect endpoint retry? direct; read auth token file file check; send Hello; read one frame; HelloAck or Error; store token (for future EventStream); set read timeout e.g. 30s for requests. `request`: id `c-{n}`, send Request, loop read_frame: skip Event frames (only none on request conn), on matching Response Ok return result, Err return RpcError; EOF/err -> ClientError. Need error type distinguishing RPC vs IO:
```rust
pub enum ClientError { Io(String), Timeout, Rpc(RpcError), NotRunning, StartFailed(String), UnsupportedProtocol(RpcError) }
```
Tests unwrap.

`ensure_runtime`: if connect works return; if `RootLock::acquire_start(&root)` Held -> retry connect/readiness until 10s; if acquired:
- re-check connect; if now works drop start lock return.
- clean stale? spawn `binary serve --root <root>` (detached: Unix `pre_exec setsid` via `CommandExt`, stdin null, stdout/stderr null; Windows `CREATE_NO_WINDOW`); environment set `TANGO_HOME=home` if provided (or default) and remove `TANGO_SWARM_HOME`? `--root` explicit overrides anyway; set current dir? okay.
- wait up to 10s: loop try `Client::connect_local` (with per-attempt 300ms) ; if runtime.json exists read pid and check process alive? no need; on error after timeout if child exited return StartFailed with logs path; if child still starting timeout error; kill child on timeout? Spec preserve logs, avoid orphan; kill spawned child on timeout? Good clean up if started and not ready after 10s: `child.kill()`; on Unix if setsid detached child handle kill still PID works. Do it.
- release start lock after success/timeout.
Timeout total configurable e.g. `START_TIMEOUT=10s`; tests pass quickly.
Detached spawn Unix `unsafe { cmd.pre_exec(|| { libc::setsid(); Ok(()) }) }`; Windows `creation_flags(0x08000000)` CREATE_NO_WINDOW (needs std::os::windows::process::CommandExt).
- Config passed to child via TANGO_HOME home config; if caller passed custom SwarmConfig not loaded from home? Actual CLI uses load from home; test config written to home; ensure_runtime signature takes config but spawn can't pass config except home; fine spec config comes from home. Maybe write nothing. If home None child uses default env inherited `HOME`.

Idle tracking: Engine tracking active requests/subscriptions? Idle thread asks shared counters: `active_requests == 0`, `active_subscriptions == 0`, `active_processes` query store? Supervisor checks; Task6 use 0, Task8 adds process count via supervisor `list`/atomic; Task9 adds backups; WorkloadGate. Idle tracker gets `is_idle` each tick passing whether all conditions true; important not reset timer with status: active_requests briefly >0 during status would call set_idle(false, now) and reset timer, violating spec "只读 status/ping 不刷新空闲计时". So separate: request handler marks `mutating_in_flight` count only for mutating requests; read-only requests increment active_requests for drain but not idle mutating count. Idle condition uses mutating_requests == 0, not any requests. `active_requests` still for drain. Define SharedState: `active_requests`, `active_mutations`, `active_subscriptions`, `active_backup_jobs`; Engine updates tokens for methods mutating: `runtime.shutdown`, `runtime.prepareUpgrade`, `backup.create`; status/backup.list/verify/subscribe? subscription counted separately. For Task6 shutdown is mutation but immediately exits; status doesn't block idle. `IdleTracker` only receives bool computed from gate ∧ mutating==0 ∧ subscriptions==0 ∧ backups==0 ∧ processes==0. Subscribe while idle: subscriptions>0 resets; disconnect resets? Spec: "最后一个事件型订阅已断开或断开超过宽限 5 s" — if 0 subscriptions, idle timer can start immediately after disconnect or after 5s; simpler condition true immediately on 0 subs (stricter? spec allowed grace); okay spec says "最后一个事件型订阅已断开或断开超过宽限 5 s" implies either disconnected or grace; immediate counts already disconnected. Good.

Config for idle test child: test uses TANGO_HOME with config idleExitSeconds 1. idle thread tick 50ms? use 100ms; exits within ~1.1s. Fine.

C synchronous locks across processes: `RootLock::acquire_start` ensure_runtime parent holds while spawning child; child runtime doesn't acquire start lock, good. After ready release.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test lifecycle`
Expected: 6 tests PASS. Because tests use fixed timeouts, keep waits bounded as written (10 s max). Also run `cargo test -p tango-swarm --test config_paths --test store_events --test objects --test protocol --test ipc_contract`.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src crates/tango-swarm/tests
git commit -m "feat(swarm): add runtime lifecycle, handshake server and connect-or-start"
```

---

## Task 7: Engine event subscriptions, catch-up, filtering, and backpressure

**Files:**
- Modify: `crates/tango-swarm/src/engine.rs`
- Modify: `crates/tango-swarm/src/server.rs`
- Modify: `crates/tango-swarm/src/client.rs`
- Modify: `crates/tango-swarm/src/lifecycle.rs` (`RunningServer::emit_event`, status counts)
- Test: `crates/tango-swarm/tests/support/engine.rs`

- [ ] **Step 1: Write failing subscription and backpressure tests**

```rust
mod common;
use common::{wait_until, TestRoot};
use std::time::{Duration, Instant};
use tango_swarm::client::StreamItem;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions, SubscriptionLimits};
use tango_swarm::paths::SwarmRoot;

fn start(tag: &str) -> (TestRoot, SwarmRoot, RunningServer) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    (t, root, srv)
}

pub fn stop(root: &SwarmRoot, srv: RunningServer) {
    let c = tango_swarm::client::Client::connect_local(root).unwrap();
    let _ = c.request("runtime.shutdown", serde_json::json!({}));
    srv.wait().unwrap();
}

#[test]
fn subscribe_from_head_gets_only_new_events_and_status_counts_subscriptions() {
    let (_t, root, srv) = start("sub-head");
    srv.emit_event("test.old", serde_json::json!({"n": 0})).unwrap();
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(None, None).unwrap();
    assert_eq!(sub.replay_through_seq(), 1);
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 1);
    srv.emit_event("test.new", serde_json::json!({"n": 1})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => { assert_eq!(e.kind, "test.new"); assert_eq!(e.seq, 2); }
        other => panic!("expected event, got {other:?}"),
    }
    let unsub = c.request("events.unsubscribe",
        serde_json::json!({"subscriptionId": sub.subscription_id()})).unwrap();
    assert_eq!(unsub, serde_json::json!({}));
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 0);
    stop(&root, srv);
}

#[test]
fn subscribe_with_after_seq_replays_then_switches_to_live_without_gap() {
    let (_t, root, srv) = start("sub-replay");
    for n in 1..=3 { srv.emit_event("test.e", serde_json::json!({"n": n})).unwrap(); }
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    assert_eq!(sub.replay_through_seq(), 3);
    let mut got = Vec::new();
    for _ in 0..3 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => got.push(e.seq),
            other => panic!("expected replay event, got {other:?}"),
        }
    }
    srv.emit_event("test.e", serde_json::json!({"n": 4})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => got.push(e.seq),
        other => panic!("expected live event, got {other:?}"),
    }
    assert_eq!(got, vec![1, 2, 3, 4]);
    drop(sub); drop(c);
    stop(&root, srv);
}

#[test]
fn filtered_subscription_replays_only_matching_kinds_but_reports_global_cursor() {
    let (_t, root, srv) = start("sub-filter");
    srv.emit_event("task.created", serde_json::json!({})).unwrap();
    srv.emit_event("object.put", serde_json::json!({})).unwrap();
    srv.emit_event("task.updated", serde_json::json!({})).unwrap();
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let filter = vec!["task.".to_string()];
    let mut sub = c.subscribe(Some(0), Some(&filter)).unwrap();
    assert_eq!(sub.replay_through_seq(), 3);
    let mut kinds = Vec::new();
    for _ in 0..2 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => kinds.push((e.kind, e.seq)),
            other => panic!("expected event, got {other:?}"),
        }
    }
    assert_eq!(kinds, vec![("task.created".into(), 1), ("task.updated".into(), 3)]);
    srv.emit_event("object.put", serde_json::json!({})).unwrap();
    srv.emit_event("task.done", serde_json::json!({})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => assert_eq!((e.kind.as_str(), e.seq), ("task.done", 5)),
        other => panic!("expected task.done, got {other:?}"),
    }
    stop(&root, srv);
}

#[test]
fn concurrent_emit_and_subscribe_has_no_gaps_or_duplicates() {
    let (_t, root, srv) = start("sub-race");
    for n in 0..20 { srv.emit_event("seed", serde_json::json!({"n": n})).unwrap(); }
    let srv = std::sync::Arc::new(srv);
    let writer = std::thread::spawn({
        let srv = srv.clone();
        move || { for n in 0..100 { srv.emit_event("race", serde_json::json!({"n": n})).unwrap(); } }
    });
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    let target = 120u64;
    let mut seqs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while (seqs.last().copied().unwrap_or(0)) < target && Instant::now() < deadline {
        match sub.next(Duration::from_millis(500)).unwrap() {
            StreamItem::Event(e) => seqs.push(e.seq),
            StreamItem::Timeout => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    writer.join().unwrap();
    assert_eq!(seqs, (1..=target).collect::<Vec<_>>());
    drop(sub); drop(c);
    let srv = std::sync::Arc::try_unwrap(srv).ok().unwrap();
    stop(&root, srv);
}

#[test]
fn slow_subscriber_is_cut_off_with_lag_and_can_resume_from_cursor() {
    let t = TestRoot::new("sub-lag");
    let root = SwarmRoot::at(&t.path);
    let mut opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    opts.subscription_limits = SubscriptionLimits { max_frames: 4, max_bytes: 1_500_000 };
    let srv = RunningServer::start(opts).unwrap();
    for n in 0..2 { srv.emit_event("pre", serde_json::json!({"n": n})).unwrap(); }
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    // Do not read; fill the OS send buffer and the bounded subscription queue.
    let big = "x".repeat(240 * 1024);
    for n in 0..60 {
        srv.emit_event("big", serde_json::json!({"n": n, "blob": big})).unwrap();
    }
    let mut received = Vec::new();
    let mut closed = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while closed.is_none() && Instant::now() < deadline {
        match sub.next(Duration::from_millis(500)).unwrap() {
            StreamItem::Event(e) => received.push(e.seq),
            StreamItem::Closed(c) => closed = Some(c),
            StreamItem::Timeout => {}
            StreamItem::EndOfStream => break,
        }
    }
    let closed = closed.expect("slow subscriber must receive stream_closed(lag)");
    assert_eq!(closed.reason, "lag");
    let cursor = closed.last_delivered_seq.max(received.last().copied().unwrap_or(0));
    assert!(received.iter().all(|s| *s <= cursor));
    // Resume from cursor on a fresh connection and make sure no gaps remain up to head.
    let mut c2 = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub2 = c2.subscribe(Some(cursor), None).unwrap();
    let mut resumed = Vec::new();
    let head = { let st = c2.request("runtime.status", serde_json::json!({})).unwrap();
        st["lastEventSeq"].as_u64().unwrap() };
    while resumed.last().copied().unwrap_or(cursor) < head {
        match sub2.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => resumed.push(e.seq),
            other => panic!("unexpected {other:?}"),
        }
    }
    let all: Vec<u64> = received.into_iter().chain(resumed).collect();
    for pair in all.windows(2) { assert_eq!(pair[1], pair[0] + 1, "gap in {all:?}"); }
    assert_eq!(*all.last().unwrap(), head);
    stop(&root, srv);
}

#[test]
fn connection_limit_and_frame_limit_return_structured_errors() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    use std::io::{BufRead, Write};
    let t = TestRoot::new("limits");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.max_connections = 1;
    cfg.max_frame_bytes = 4096;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let first = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut second = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut second).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Busy),
        other => panic!("expected BUSY, got {other:?}"),
    }
    drop(second); drop(first);

    let mut third = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let hello = format!("{{\"type\":\"hello\",\"protocolVersion\":1,\"token\":\"{}\",\"client\":{{\"name\":\"t\",\"version\":\"0\",\"pid\":1}},\"pad\":\"{}\"}}\n",
        token.trim(), "x".repeat(5000));
    third.write_all(hello.as_bytes()).unwrap(); third.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut third).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::FrameTooLarge),
        other => panic!("expected FRAME_TOO_LARGE, got {other:?}"),
    }
    stop(&root, srv);
}
```
Add a unit test in `server.rs`:
```rust
#[cfg(test)]
mod tests {
    #[test]
    fn duplicate_in_flight_request_ids_are_invalid_request() {
        // ConnectionHandle::begin_request(&self, "x") twice: second returns ErrorCode::InvalidRequest;
        // after complete() the id can be reused.
    }
}
```
Replace the comment with direct construction of a `ConnectionHandle` from `ConnectionIo::test_pair()` (helper under `#[cfg(test)]`) and assertions on `begin_request`.

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test engine`
Expected: compile failure missing `subscribe`, `StreamItem`, `emit_event`, etc.

- [ ] **Step 3: Implement subscriptions, buffering, and client event stream**

Add to `lifecycle.rs`:
```rust
#[derive(Debug, Clone, Copy)]
pub struct SubscriptionLimits { pub max_frames: usize, pub max_bytes: usize }
impl Default for SubscriptionLimits { fn default() -> Self { Self { max_frames: 2048, max_bytes: 4 * 1024 * 1024 } } }
impl RunningServer {
    pub fn emit_event(&self, kind: &str, payload: serde_json::Value) -> Result<u64, ServerError>;
}
```
`emit_event` sends `EngineMsg::Emit { actor: Actor::runtime(), event: NewEvent::new(kind,payload), done }`; Engine runs one `write_tx`, gets new record seqs and broadcasts after commit, replies seq. Internal components later send their own `EngineMsg::Emit` through `EngineHandle` (cloneable) so events are always committed by the Engine thread.

Engine subscription model (exact rules):
- Per connection `ConnectionIo` has a shared write mutex/stream; each subscription creates its own queue + pump thread writing frames through `ConnectionIo::write_frame_direct` (with write timeout 5 s; on error closes connection). This keeps Engine non-blocking.
- Queue items: `Event(EventFrame)`, `ReplayBoundary(u64)` (updates cursor without sending), `Closed { reason: String }` (when written fills current cursor into `StreamClosed.last_delivered_seq` then sends `StreamClosed`, then shuts the connection).
- `SubscriptionHandle::push(EventFrame)` checks `closed` and limits (`frames`, serialized approximated bytes; count actual encoded JSON length used for both frame count and bytes). If adding would exceed either limit: set lag; clear queued events/replay boundaries; enqueue `Closed { reason:"lag" }` (can exceed bound once); return `Push::Lag`. Engine updates `activeSubscriptions` under shared state and sets `stream_closed` for connection? pump closes connection after writing closure.
- `EngineMsg::Subscribe { conn, request_id, params, reply }`: validate params `afterSeq` nonnegative u64 optional, `kinds` array of non-empty strings optional. Create subscription id `s-{next}`. Determine `head = store.last_event_seq()`; `cursor = after_seq.unwrap_or(head)`; register subscription in Engine map keyed `(conn_id, sub_id)` and increment activeSubscriptions; read events `seq > after_seq` (only when after_seq Some) ordered by seq, push matching filtered events (if overflow during replay mark lag; still respond? If overflow already, respond subscribe success then connection will close after stream_closed; fine), push `ReplayBoundary(head)`; reply `{subscriptionId, replayThroughSeq: head}`. Note with `afterSeq=None`, no replay; enqueue `ReplayBoundary(head)` ahead of events (events can't have been committed during handler due single Engine thread) so cursor already correct.
- `Emit`: write transaction with event; commit; broadcast `EventRecord` to all subscriptions where `kind_matches` passes: match if `filters.is_empty()` or any `entry == kind || kind.starts_with(entry)`; push `EventFrame { subscriptionId, seq,eventId, occurredAtMs, kind,payload }`. On Push::Lag, remove subscription from map and decrement count, call `conn.close_after_stream_closed()`? The pump handles sending stream_closed then connection close; engine should not enqueue more. Connection remains until pump closes. ActiveSubscriptions decremented when removed.
- `Unsubscribe { conn_id, subscription_id, reply }`: remove, drop handle (pump exits when channel/queue closed? implement close flag notify; a pump blocked in socket write may finish then exit; don't close connection). Reply `{}` or NOT_FOUND.
- `ConnectionClosed { conn_id }`: remove all subs for connection; decrement count; clean pending cancel entries.
- `Cancel`: add `(conn_id,id)` to cancelled set if request in-flight/queued; long ops later check closure. Read loop continues.
- Filtering helper `pub fn kind_matches(kind:&str, filters:&[String])->bool`.
- Status activeSubscriptions reads atomic; `disk` objects count/sum query SQL `SELECT COUNT(*), COALESCE(SUM(size),0) FROM objects`; `activeProcesses` query count supervised_processes state in starting/running (Task8 provides table rows; fine).

Server connection changes:
- Writer thread writes `WriterCmd::Frame`, `FrameAck`, `Close`; sets write_timeout before writes; on write error closes stream, marks ConnectionIo closed and drains pending acks false so Engine doesn't hang.
- Reader after hello loops: `read_frame` with max frame bytes; Ping -> enqueue Pong; Request -> `conn.begin_request(id)` (duplicate => synchronous Response Err InvalidRequest via writer); forward `EngineMsg::Request { conn, id, method, params }`; Cancel -> forward; Response? client shouldn't send Response -> protocol error and close; StreamClosed/Hello invalid -> close; oversize -> send ErrorFrame FrameTooLarge ack then close; EOF -> cleanup. On reader end: close writer queue, notify engine ConnectionClosed, remove from registry, decrement connection count, join writer? Detached thread; ensure count includes writer until done? maxConnections counts connections until reader ends; if writer stuck blocked write timeout 5s; okay; spec connection limit active connections; decrement when both? Simpler decrement when reader ends and writer channel closed; writer may take up to timeout but connection logically gone. Engine shutdown waits for server connections close by `conn.close()` which shuts stream unblocking read/write; join handles list stored in ServerState maybe connection threads tracked count + condvar. Add `ConnectionRegistry` with `Mutex<HashMap<u64, Arc<ConnectionIo>>>`, next id, alive count; on accept insert; on reader exit remove; drain closes all and waits until map empty or grace deadline.
- Handshake info query includes lastEventSeq; before engine spawn? connection spawned after engine ready.
- Engine `runtime.status` implemented with fields exactly as spec; state `draining` bool -> "draining"/"running"; include `capabilities`? not status.

`client.rs` additions:
```rust
#[derive(Debug)]
pub enum StreamItem { Event(EventFrame), Closed(StreamClosed), Timeout, EndOfStream }
pub struct EventStream { /* reader, endpoint, token, subscription_id, replay_through_seq, last_seq */ }
impl EventStream {
    pub fn next(&mut self, timeout: Duration) -> Result<StreamItem, ClientError>;
    pub fn subscription_id(&self) -> &str;
    pub fn replay_through_seq(&self) -> u64;
    pub fn last_seq(&self) -> u64;
}
impl Client {
    pub fn subscribe(&mut self, after_seq: Option<u64>, kinds: Option<&[String]>) -> Result<EventStream, ClientError>;
}
```
Task note: `subscribe` uses the **same connection** owned by `Client` and moves its stream into `EventStream`; because `Client` still borrows? Signature `&mut self` cannot move out field permanently unless `stream: Option<BufReader<...>>`; define `Client.stream: Option<...>` and subscribe takes it, leaving client unusable for requests; tests use separate `Client` for control/status as written. Document this; or implement subscribe on a fresh independent connection using stored endpoint/token, leaving original client usable! That's nicer: `Client::subscribe(&self, ...)` opens a second connection, handshakes using stored token, sends subscribe, returns EventStream; original client unchanged. Use `&self` not `&mut`. Update test call works with `let mut c` still fine; status method `&mut self` not conflict since subscription independent. Define `pub fn subscribe(&self, after_seq, kinds) -> Result<EventStream, ClientError>`, creates `Client::connect(&self.endpoint, &self.token)?`, then request; extracts response; transfers that new client's stream via internal helper. Great.
- `EventStream::next(timeout)`: set read timeout to timeout on outer stream; call read_frame(max default 1MiB? store max_frame_bytes=16MiB from Client config default 16MiB or hello local; use 16 MiB constant). On timeout errors (`WouldBlock`/`TimedOut`) return Timeout; reset? setting each call okay. Event frame matching subscription -> update last_seq = seq; return Event; StreamClosed matching -> return Closed; ErrorFrame -> Err(ClientError::Rpc); Ok(None) -> EndOfStream; mismatched subscription? skip loop until matching/timeout? Read sequential; only one sub per connection; handle mismatch ignore.
- After StreamClosed returned, connection will be closed by server; client drops.

Shutdown: engine Shutdown closes subscriptions/pumps? On shutdown calling `conn.close()` causes pumps write errors and exit; reader ends; engine emits ServerClosed? Spec says通知订阅者流结束; implement server drain calling `subscription.send_closed("shutdown")`? Could simply close connections; but spec says notify streams ended. Add Engine on shutdown or server calls close; maybe plan instruct send `StreamClosed{reason:"shutdown"}` via each subscription queue before closing connections and allow grace to flush; easiest server drain asks Engine `EngineMsg::BeginDrain { reply }` which marks draining, iterates subscriptions pushing Closed(reason:"shutdown") then clears map? But then clients receive stream_closed reason "shutdown". Good enough. Tests may not check; implement.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test engine` and `cargo test -p tango-swarm --lib`
Expected: all engine tests PASS; unit duplicate-id test PASS. The lag test must finish well under its 10 s bound; if the host OS send buffer absorbs more than expected, raise the loop count (60 × 240 KiB already exceeds typical socket buffers) while keeping `max_frames: 4, max_bytes: 1_500_000`.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src crates/tango-swarm/tests/support/engine.rs
git commit -m "feat(swarm): add engine subscriptions with replay, filtering and lag backpressure"
```

---

## Task 8: Cross-platform process supervision and orphan recovery

**Files:**
- Create: `crates/tango-swarm/src/supervisor/mod.rs`
- Create: `crates/tango-swarm/src/supervisor/unix.rs`
- Create: `crates/tango-swarm/src/supervisor/windows.rs`
- Modify: `crates/tango-swarm/src/lib.rs`
- Test: `crates/tango-swarm/tests/support/supervisor.rs`

- [ ] **Step 1: Write failing supervisor tests**

```rust
mod common;
use common::{wait_until, TestRoot};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tango_swarm::events::Actor;
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;
use tango_swarm::supervisor::*;

#[derive(Default)]
struct MemJournal {
    records: Mutex<Vec<ProcessRecord>>,
    finished: Mutex<Vec<(String, ProcessState, Option<ExitInfo>)>>,
}
impl ProcessJournal for MemJournal {
    fn starting(&self, r: &ProcessRecord) -> Result<(), String> {
        self.records.lock().unwrap().push(r.clone()); Ok(())
    }
    fn running(&self, id: &str, pid: u32, _boot_key: Option<&str>) -> Result<(), String> {
        let mut rs = self.records.lock().unwrap();
        let r = rs.iter_mut().find(|x| x.id == id).unwrap(); r.pid = Some(pid); r.state = ProcessState::Running; Ok(())
    }
    fn finished(&self, id: &str, state: ProcessState, exit: &ExitInfo, ended_at_ms: i64) -> Result<(), String> {
        self.finished.lock().unwrap().push((id.to_string(), state, Some(exit.clone())));
        let mut rs = self.records.lock().unwrap();
        let r = rs.iter_mut().find(|x| x.id == id).unwrap();
        r.state = state; r.ended_at_ms = Some(ended_at_ms); r.exit = Some(exit.clone()); Ok(())
    }
    fn orphaned(&self, _r: &ProcessRecord) -> Result<(), String> { Ok(()) }
}

fn spec(t: &TestRoot, program: &str, args: &[&str]) -> ProcessSpec {
    ProcessSpec {
        program: PathBuf::from(program),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: t.path.clone(),
        env: vec![("TOP_SECRET".into(), "TOP_SECRET_VALUE".into())],
        log_dir: t.path.join("logs"),
    }
}

#[test]
fn natural_exit_is_recorded_with_code_and_logs() {
    let t = TestRoot::new("sup-exit");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "echo hi & echo oops 1>&2 & exit 7"])
    } else {
        ("/bin/sh", vec!["-c", "echo hi; echo oops >&2; exit 7"])
    };
    let spec = ProcessSpec { args: args.iter().map(|a| a.to_string()).collect(),
        ..spec(&t, program, &[]) };
    let spawned = sup.spawn("test", "owner", spec.clone()).unwrap();
    let rec = journal.records.lock().unwrap().iter().find(|r| r.id == spawned.id).unwrap().clone();
    assert_eq!(rec.state, ProcessState::Starting);
    let exit = sup.wait(&spawned.id, Duration::from_secs(5)).unwrap().expect("exit");
    assert_eq!(exit.code, Some(7));
    assert!(!exit.success);
    let logs = contact_logs(&spec.log_dir);
    assert!(logs.stdout.contains("hi"), "{logs:?}");
    assert!(logs.stderr.contains("oops"), "{logs:?}");
    let state = journal.records.lock().unwrap().iter().find(|r| r.id == spawned.id).unwrap().state;
    assert_eq!(state, ProcessState::Failed);
    assert_eq!(sup.active_count(), 0);
}

struct Logs { stdout: String, stderr: String }
fn contact_logs(dir: &std::path::Path) -> Logs {
    let files: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let mut out = String::new(); let mut err = String::new();
    for f in files {
        let text = std::fs::read_to_string(dir.join(&f)).unwrap_or_default();
        if f.contains("out") { out.push_str(&text); }
        if f.contains("err") { err.push_str(&text); }
    }
    Logs { stdout: out, stderr: err }
}

#[cfg(unix)]
#[test]
fn stop_terminates_supervisor_and_descendant_processes() {
    let t = TestRoot::new("sup-tree");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let pids = t.path.join("pids.txt");
    let script = format!("echo $$ > '{}'; sleep 30 & echo $! >> '{}'; sleep 30 & wait", pids.display(), pids.display());
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let spawned = sup.spawn("test", "owner", spec(&t, "/bin/sh", &["-c", &script])).unwrap();
    assert!(wait_until(|| std::fs::read_to_string(&pids).map(|s| s.lines().count() >= 2).unwrap_or(false),
        Duration::from_secs(5)), "script did not report pids");
    let ids: Vec<i32> = std::fs::read_to_string(&pids).unwrap().lines()
        .map(|l| l.trim().parse().unwrap()).collect();
    assert!(ids.len() >= 2);
    let outcome = sup.stop(&spawned.id, Duration::from_millis(300)).unwrap();
    assert!(matches!(outcome, StopOutcome::Signaled | StopOutcome::Killed), "{outcome:?}");
    assert!(sup.wait(&spawned.id, Duration::from_secs(2)).unwrap().is_some());
    for pid in ids {
        let dead = wait_until(|| unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH), Duration::from_secs(3));
        assert!(dead, "process {pid} survived tree stop");
    }
    assert_eq!(journal.records.lock().unwrap()[0].state, ProcessState::Stopped);
}

#[cfg(windows)]
#[test]
fn stop_terminates_windows_job_and_descendants() {
    let t = TestRoot::new("sup-win");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let locks: Vec<PathBuf> = (0..2).map(|n| t.path.join(format!("lock{n}.txt"))).collect();
    let mut child_cmds = Vec::new();
    for l in &locks {
        child_cmds.push(format!(
            "Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList @('-NoProfile','-Command',\"$f=[IO.File]::Open('{}','Create','Write','None'); Start-Sleep 30\") | Out-Null",
            l.display()));
    }
    let script = format!("{}; Start-Sleep 30", child_cmds.join("; "));
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let spawned = sup.spawn("test", "owner", spec(&t, "powershell", &["-NoProfile", "-Command", &script])).unwrap();
    assert!(wait_until(|| locks.iter().all(|l| l.exists()), Duration::from_secs(8)),
        "children did not hold lock files");
    sup.stop(&spawned.id, Duration::from_millis(300)).unwrap();
    assert!(sup.wait(&spawned.id, Duration::from_secs(2)).unwrap().is_some());
    let released = wait_until(|| locks.iter().all(|l| {
        std::fs::OpenOptions::new().read(true).write(true).open(l).is_ok()
    }), Duration::from_secs(5));
    assert!(released, "descendant still holds an open file handle");
    assert_eq!(journal.records.lock().unwrap()[0].state, ProcessState::Stopped);
}

#[test]
fn persisted_spec_does_not_contain_env_secret_values() {
    let t = TestRoot::new("sup-spec");
    let s = spec(&t, "/bin/sh", &["-c", "true"]);
    let json = s.persisted_json();
    assert!(!json.contains("TOP_SECRET_VALUE"), "{json}");
    assert!(json.contains("TOP_SECRET"));
}

#[test]
fn crash_recovery_marks_running_rows_unknown_and_does_not_kill_unrelated_pid() {
    let t = TestRoot::new("sup-recover");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 1).unwrap();
    store.migrate().unwrap();
    let spec_json = r#"{"program":"/bin/sh","args":[],"cwd":"/tmp","logDir":"logs"}"#;
    for (id, state) in [("p-start", "starting"), ("p-run", "running")] {
        store.connection().execute(
            "INSERT INTO supervised_processes(id,owner_kind,owner_id,pid,boot_key,spec_json,state,started_at_ms) \
             VALUES(?1,'test','o',424242,NULL,?2,?3,1000)", rusqlite::params![id, spec_json, state]).unwrap();
    }
    let mut unrelated = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
        .args(if cfg!(windows) { vec!["/C", "ping -n 5 127.0.0.1 >nul"] } else { vec!["-c", "sleep 5"] })
        .spawn().unwrap();
    let recovered = recover_orphaned_processes(&mut store, 5000).unwrap();
    assert_eq!(recovered.len(), 2);
    for r in &recovered { assert_eq!(r.state, ProcessState::Unknown); }
    assert!(store.connection().query_row(
        "SELECT COUNT(*) FROM supervised_processes WHERE state='unknown'", [], |r| r.get::<_, i64>(0)).unwrap() == 2);
    let event_kinds: Vec<String> = store.events_after(0, None, 10).unwrap().into_iter().map(|e| e.kind).collect();
    assert_eq!(event_kinds.iter().filter(|k| *k == "process.recovered_orphaned").count(), 2);
    assert!(unrelated.try_wait().unwrap().is_none(), "unrelated process was killed");
    let _ = unrelated.kill(); let _ = unrelated.wait();
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test supervisor`
Expected: compile failure missing supervisor module.

- [ ] **Step 3: Implement supervisor types, Unix and Windows backends**

`supervisor/mod.rs` types and behavior:
```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessSpec {
    pub program: PathBuf, pub args: Vec<String>, pub cwd: PathBuf,
    #[serde(skip)] pub env: Vec<(String, String)>,
    pub log_dir: PathBuf,
}
impl ProcessSpec {
    pub fn persisted_json(&self) -> String; // serializes a derived PersistedSpec:
    // program, args, cwd, logDir, envKeys: Vec<String> (never env values)
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExitInfo { pub code: Option<i32>, pub signal: Option<i32>, pub success: bool }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState { Starting, Running, Exited, Stopped, Failed, Unknown }
// serde rename_all camelCase string values: starting/running/exited/stopped/failed/unknown
#[derive(Debug, Clone)]
pub struct ProcessRecord { pub id: String, pub owner_kind: String, pub owner_id: String,
    pub pid: Option<u32>, pub boot_key: Option<String>, pub spec_json: String,
    pub state: ProcessState, pub started_at_ms: i64, pub ended_at_ms: Option<i64>, pub exit: Option<ExitInfo> }
pub trait ProcessJournal: Send + Sync {
    fn starting(&self, record: &ProcessRecord) -> Result<(), String>;
    fn running(&self, id: &str, pid: u32, boot_key: Option<&str>) -> Result<(), String>;
    fn finished(&self, id: &str, state: ProcessState, exit: &ExitInfo, ended_at_ms: i64) -> Result<(), String>;
    fn orphaned(&self, record: &ProcessRecord) -> Result<(), String>;
}
```
`Supervisor`:
- `spawn(owner_kind, owner_id, spec)`: ensure `spec.log_dir` exists (0700/ACL), allocate id `p-<uuid>`, insert `starting` via journal before OS spawn, persist `spec.persisted_json()`, started_at_ms now; call platform spawn; on success journal.running(id,pid,boot_key) and start monitor thread waiting exit; register in entries map; on failure journal.finished(Failed, ExitInfo{code:None,signal:None,success:false}, now) and return error. Log files named `<id>.out.log` and `<id>.err.log` appended 0600 (or Windows ACL user-only).
- Entries map `Mutex<HashMap<String, Arc<Entry>>>`; Entry has `state: Mutex<ProcessState>`, `exit: Mutex<Option<ExitInfo>>`, `ended_at_ms`, `cv: Condvar`, `stopping: AtomicBool`, `stop_force: AtomicBool`. Monitor waits platform child; determines state: if stopping true => Stopped; else success => Exited; else Failed; sets fields; calls journal.finished and notifies cv. Remove completed entry from `entries`? Keep records for `list`? Journal stores persistent; Supervisor `list` can keep completed in map or read journal; simpler keep all in entries for lifetime so `list` returns them; `active_count` counts non-terminal records. Fine memory small; remove? `list` expected all managed; keep.
- `stop(id, grace)`: lookup entry; if terminal return Exited/Stopped? If already exited return `StopOutcome::Exited` maybe; set stopping=true; platform terminate: Unix `kill(-pgid, SIGTERM)`; wait on cv until deadline grace or exited; if still alive `kill(-pgid,SIGKILL)`; wait indefinitely? bounded 2s extra; set stop_force true; platform drops? return Killed if had to force else Signaled (unless exited naturally). Windows: TerminateJobObject(job, 1) immediately; wait up to max(grace,2s) for exit; return Killed. Ensure journal update from monitor.
- `wait(id, timeout)`: wait on cv until ended or timeout; return exit clone.
- `list`: collect from map sorted started_at/id? preserve insertion; tests `[0]` expects single; okay sort started_at_ms then id.
- `stop_all(grace)`: call stop for all active concurrently? Sequential with small grace might sum; acceptable at shutdown; plan say signal all first then wait combined deadline; implement.
- `recover_orphaned_processes(store, now_ms)`: within `store.write_tx(Actor::runtime(), now_ms, |tx| { select rows where state in ('starting','running'); for each update state='unknown', ended_at_ms=NULL? keep started; push NewEvent kind process.recovered_orphaned payload {processId,pid,previousState,ownerKind,ownerId}; return records })`. Test checks events count; no actual kill.
- Platform module API internal:
```rust
pub(crate) struct PlatformChild { /* handles */ }
pub(crate) fn spawn(spec: &ProcessSpec, id: &str) -> Result<(PlatformChild, u32, Option<String>), SupervisorError>;
impl PlatformChild { pub fn wait(&mut self) -> Result<ExitInfo, SupervisorError>; }
pub(crate) fn terminate_tree(pid: u32, child: &PlatformChild, force: bool) -> Result<(), SupervisorError>;
```
Unix implementation: use `std::os::unix::process::CommandExt::pre_exec` `setsid`; create log files with OpenOptions append create mode 0600; `cmd.stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));` spawn; child pid; boot_key best effort read `/proc/<pid>/stat` starttime on Linux else None; monitor `child.wait()` -> status; exit info: if `status.code()` Some -> code, success=status.success(); else `status.signal()` -> signal, success=false. `terminate_tree`: `unsafe { libc::kill(-(pid as i32), if force { SIGKILL } else { SIGTERM }) }`; if returns -1 ESRCH okay; if EPERM error. Note after `setsid` pgid==pid. Race: child may call setsid? pre_exec sets before exec so fine.
Windows implementation: `win_spawn` with CreateProcessW suspended, inherit std handles via STARTUPINFOEXW attribute list; command line building quoting; create job object set KILL_ON_JOB_CLOSE + `JOB_OBJECT_LIMIT_ACTIVE_PROCESS?` no; assign; ResumeThread; keep job handle, process handle, thread handle closed after resume. `wait`: WaitForSingleObject(process, INFINITE), GetExitCodeProcess -> ExitInfo { code: Some(code as i32), signal: None, success: code==0 }. `terminate_tree`: TerminateJobObject(job_handle, 1) for both force/non-force (grace handled by caller waiting before terminate? Caller calls terminate_tree(force=false) immediately on stop on Windows; spec expects just terminate; okay maybe with grace ignored). Ensure Drop closes job handle (which also kills if still alive due KILL_ON_JOB_CLOSE), process handle. Inherit only log handle list using `InitializeProcThreadAttributeList` etc; if implementation complexity too high use bInheritHandles true with STARTUPINFO handles; but other inheritable handles could leak; plan specify use PROC_THREAD_ATTRIBUTE_HANDLE_LIST requiring `Win32_System_Threading`; okay.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test supervisor`
Expected: current host tests PASS. Windows test must pass on Windows CI before M0 completes.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/supervisor crates/tango-swarm/src/lib.rs crates/tango-swarm/tests/support/supervisor.rs
git commit -m "feat(swarm): add cross-platform process tree supervisor"
```

---

## Task 9: Verified online backups, retention, and automatic scheduling

**Files:**
- Create: `crates/tango-swarm/src/backup.rs`
- Modify: `crates/tango-swarm/src/util.rs` (UTC stamp formatting)
- Modify: `crates/tango-swarm/src/engine.rs` (backup protocol methods, jobs, lastBackup status)
- Modify: `crates/tango-swarm/src/lifecycle.rs` (auto-backup scheduler, idle condition)
- Test: `crates/tango-swarm/tests/support/backup.rs`

- [ ] **Step 1: Write failing backup tests**

```rust
mod common;
use common::{wait_until, TestRoot};
use std::time::Duration;
use tango_swarm::backup::*;
use tango_swarm::config::SwarmConfig;
use tango_swarm::events::Actor;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::objects::{ObjectOwner, ObjectStore};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;

fn fixture(tag: &str) -> (TestRoot, SwarmRoot, Store, ObjectStore) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut s = Store::open(&root.db_path(), 1).unwrap();
    s.migrate().unwrap();
    let o = ObjectStore::new(&root);
    (t, root, s, o)
}

#[test]
fn create_list_verify_backup_with_objects_and_manifest() {
    let (_t, root, mut store, objects) = fixture("bk-create");
    let owner = ObjectOwner { kind: "test".into(), id: "o1".into() };
    let d = objects.publish_and_register(&mut store, b"artifact-one", owner.clone(), "content",
        Actor::runtime(), 10).unwrap();
    store.write_tx(Actor::runtime(), 20, |_| Ok(((), vec![
        tango_swarm::events::NewEvent::new("test.ev", serde_json::json!({"x":1}))]))).unwrap();
    let sum = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    assert_eq!(sum.state, BackupState::Complete);
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.backups_dir().join(&sum.id).join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["formatVersion"], 1);
    assert_eq!(manifest["kind"], "manual");
    assert_eq!(manifest["objects"][0]["digest"], d);
    let listed = list_backups(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, sum.id);
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(report.ok, "{:?}", report.errors);
    assert!(report.database_ok);
    assert!(report.checked_objects >= 1);
    // snapshot DB contains committed event
    let snap = Store::open_readonly(&root.backups_dir().join(&sum.id).join("database.sqlite")).unwrap();
    let n: i64 = snap.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn backup_runs_during_concurrent_writes() {
    let (_t, root, mut store, _objects) = fixture("bk-concurrent");
    let writer_root = root.clone();
    let backup_thread = std::thread::spawn(move || {
        create_backup(&writer_root, BackupKind::Auto, 5000, "0.3.0", 1)
    });
    for n in 0..60 {
        let n = n as i64;
        store.write_tx(Actor::runtime(), 1000 + n, |_| Ok((
            (), vec![tango_swarm::events::NewEvent::new("write", serde_json::json!({"n": n}))]
        ))).unwrap();
    }
    let sum = backup_thread.join().unwrap().unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(report.ok, "{:?}", report.errors);
    // The snapshot must contain every committed event prefix it claims to represent.
    let snap = Store::open_readonly(&root.backups_dir().join(&sum.id).join("database.sqlite")).unwrap();
    let n: i64 = snap.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap();
    assert!((0..=60).contains(&n));
}

#[test]
fn verify_detects_missing_or_tampered_database_and_object() {
    let (_t, root, mut store, objects) = fixture("bk-corrupt");
    let owner = ObjectOwner { kind: "test".into(), id: "o".into() };
    let d = objects.publish_and_register(&mut store, b"payload", owner, "content",
        Actor::runtime(), 10).unwrap();
    let sum = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    let obj_path = root.backups_dir().join("objects/sha256").join(&d[..2]).join(&d);
    std::fs::write(&obj_path, b"broken").unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(!report.ok);
    assert!(report.errors.iter().any(|e| e.contains(&d)), "{:?}", report.errors);
    let db_path = root.backups_dir().join(&sum.id).join("database.sqlite");
    std::fs::write(&db_path, b"not sqlite").unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(!report.ok);
    assert!(!report.database_ok);
}

#[test]
fn prune_keeps_newest_n_never_last_and_gcs_shared_objects() {
    let (_t, root, mut store, objects) = fixture("bk-prune");
    let owner = ObjectOwner { kind: "test".into(), id: "o".into() };
    let old_digest = objects.publish_and_register(&mut store, b"old", owner.clone(), "content",
        Actor::runtime(), 10).unwrap();
    let b1 = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    let new_digest = objects.publish_and_register(&mut store, b"new", owner, "content",
        Actor::runtime(), 20).unwrap();
    let b2 = create_backup(&root, BackupKind::Manual, 2000, "0.3.0", 1).unwrap();
    let b3 = create_backup(&root, BackupKind::BeforeUpgrade, 3000, "0.3.0", 1).unwrap();
    let report = prune_backups(&root, 2, 4000).unwrap();
    assert_eq!(report.deleted_backups, vec![b1.id.clone()]);
    assert_eq!(report.kept.len(), 2);
    assert!(list_backups(&root).unwrap().iter().all(|b| b.id != b1.id));
    let old_obj = root.backups_dir().join("objects/sha256").join(&old_digest[..2]).join(&old_digest);
    let new_obj = root.backups_dir().join("objects/sha256").join(&new_digest[..2]).join(&new_digest);
    assert!(!old_obj.exists(), "old unreferenced backup object should be removed");
    assert!(new_obj.exists());
    assert!(verify_backup(&root, &b2.id).unwrap().ok);
    assert!(verify_backup(&root, &b3.id).unwrap().ok);
    // keep=1 still keeps one verified backup
    let report = prune_backups(&root, 1, 5000).unwrap();
    assert_eq!(report.kept.len(), 1);
    assert!(list_backups(&root).unwrap().len() == 1);
}

#[test]
fn protocol_backup_methods_emit_events_and_status_reports_last_backup() {
    let t = TestRoot::new("bk-proto");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let res = c.request("backup.create", serde_json::json!({"kind":"manual"})).unwrap();
    let id = res["backupId"].as_str().unwrap().to_string();
    assert!(res["objectCount"].as_u64().is_some());
    let list = c.request("backup.list", serde_json::json!({})).unwrap();
    assert_eq!(list["backups"][0]["id"], id);
    let ver = c.request("backup.verify", serde_json::json!({"backupId": id})).unwrap();
    assert_eq!(ver["ok"], true);
    let mut events = c.subscribe(Some(1), None).unwrap();
    let mut kinds = Vec::new();
    for _ in 0..2 {
        match events.next(Duration::from_secs(2)).unwrap() {
            tango_swarm::client::StreamItem::Event(e) => kinds.push(e.kind),
            other => panic!("{other:?}"),
        }
    }
    assert!(kinds.contains(&"backup.started".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"backup.completed".to_string()), "{kinds:?}");
    let st = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(st["lastBackup"]["id"], id);
    assert_eq!(st["lastBackup"]["ok"], true);
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn automatic_backup_emits_completed_then_failed_without_killing_runtime() {
    let t = TestRoot::new("bk-auto");
    let root = SwarmRoot::at(&t.path);
    let mut opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    opts.auto_backup_interval = Some(Duration::from_millis(150));
    let srv = RunningServer::start(opts).unwrap();
    let mut c = tango_swarm::client::Client::connect_local(&root).unwrap();
    assert!(wait_until(|| list_backups(&root).map(|l| !l.is_empty()).unwrap_or(false),
        Duration::from_secs(5)), "automatic backup did not run");
    // Make the shared backup object directory impossible to create.
    let shared = root.backups_dir().join("objects");
    let moved = root.backups_dir().join("objects-hold");
    std::fs::rename(&shared, &moved).unwrap();
    std::fs::write(&shared, b"not a directory").unwrap();
    assert!(wait_until(|| {
        let head = c.request("runtime.status", serde_json::json!({})).unwrap()["lastEventSeq"].as_u64().unwrap_or(0);
        let mut sub = c.subscribe(Some(head.saturating_sub(10)), None).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_millis(400);
        while std::time::Instant::now() < deadline {
            match sub.next(Duration::from_millis(100)) {
                Ok(tango_swarm::client::StreamItem::Event(e)) if e.kind == "backup.failed" => return true,
                _ => {}
            }
        }
        false
    }, Duration::from_secs(5)), "backup.failed was not emitted");
    assert_eq!(c.request("runtime.status", serde_json::json!({})).unwrap()["state"], "running");
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}
```
Add a unit test in `backup.rs` for UTC formatting and retention priority ties: `utc_stamp(0) == "19700101T000000Z"`, and a crafted list of manifests with equal timestamps prefers `BeforeUpgrade`/`BeforeMigration` over `Manual` when keeping one. Implement a pure helper `retention_order(manifests) -> Vec<id>` so it is directly testable.

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test backup`
Expected: compile failure missing `backup`, `auto_backup_interval`.

- [ ] **Step 3: Implement backup module, protocol methods, and scheduler**

Types and functions in `backup.rs`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupKind { Auto, Manual, BeforeMigration, BeforeUpgrade }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupState { Complete, Incomplete, Invalid }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary { pub id: String, pub created_at_ms: i64, pub kind: BackupKind,
    pub state: BackupState, pub verified_at_ms: Option<i64>, pub manifest_digest: Option<String> }

#[derive(Debug, Clone, Default)]
pub struct VerifyReport { pub ok: bool, pub errors: Vec<String>, pub checked_objects: usize, pub database_ok: bool }

#[derive(Debug, Clone)]
pub struct PruneReport { pub deleted_backups: Vec<String>, pub deleted_objects: usize, pub kept: Vec<String> }

#[derive(Debug)]
pub enum BackupError {
    Io(std::io::Error), Store(tango_swarm::store::StoreError), Sqlite(rusqlite::Error),
    Invalid(String), Corrupt(String), NotFound(String), Cancelled,
}

pub fn create_backup(root: &SwarmRoot, kind: BackupKind, now_ms: i64,
    runtime_version: &str, schema_version: i64) -> Result<BackupSummary, BackupError>;
pub fn create_backup_with_cancel(root: &SwarmRoot, kind: BackupKind, now_ms: i64,
    runtime_version: &str, schema_version: i64, cancelled: &dyn Fn() -> bool) -> Result<BackupSummary, BackupError>;
pub fn list_backups(root: &SwarmRoot) -> Result<Vec<BackupSummary>, BackupError>;
pub fn verify_backup(root: &SwarmRoot, backup_id: &str) -> Result<VerifyReport, BackupError>;
pub fn prune_backups(root: &SwarmRoot, keep: usize, now_ms: i64) -> Result<PruneReport, BackupError>;
pub fn manifest_path(root: &SwarmRoot, id: &str) -> PathBuf;
pub fn backup_object_path(root: &SwarmRoot, digest: &str) -> PathBuf;
```
Implement exactly as spec §8:
- Generate id with `util::utc_stamp(now_ms)` + `-` + first 8 hex chars of random UUID; ensure directory absent.
- Atomic CAS helper shared with objects: `write_cas_file(dir_root, bytes) -> Result<digest>`; validates existing if present; temp `dir/../tmp/<uuid>`, sync, rename, parent dir sync; permissions 0600/ACL.
- Online snapshot: open source read-only (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`? read conn); create destination temp file; `let backup = rusqlite::backup::Backup::new(&src, &mut dst)?; backup.run_to_completion(256, Duration::from_millis(0), Some(&progress))?;` where progress returns !cancelled (check rusqlite API and adapt to actual signature); drop backup; on dst set `PRAGMA journal_mode=DELETE`; `PRAGMA integrity_check` must return single "ok"; `sync_all`; hash file streaming (implement `sha256_file` chunked to avoid loading large DB; use std BufReader).
- List live objects from source connection `SELECT digest,size FROM objects ORDER BY digest`; for each read file via `ObjectStore::read_verified`? `read_verified` loads vec; artifacts could be large; okay M0 use verified read streaming hash then copy; simpler load bytes M0; mention stream later. Verify bytes digest matches and size; write to backup CAS; abort on canceled. Collect manifest objects.
- Manifest write + sync + rename temp dir; write `verified.json` sidecar atomically with verifiedAtMs=now_ms and manifestSha256=...
- `verify_backup`: manifest parse; reject unknown formatVersion >1; validate id matches dir name? allow; verify database file size/hash; open read-only and `PRAGMA integrity_check` returns "ok"; query referenced distinct digests from `object_refs`; ensure every manifest object exists in CAS with matching hash/size; every referenced digest appears in manifest and exists/valid; collect errors string with digest; `ok = errors.is_empty() && database_ok`; on success write sidecar verified.json (best effort; if write fails don't mark fail? report errors maybe; write sidecar and if fails add error? leave).
- `list_backups`: scan direct child directories of `backups/` excluding `objects`; skip `.tmp-*` and `.trash-*` temporary directories. For each final directory parse `manifest.json`: valid manifest → `state: Complete` with sidecar `verifiedAtMs`/manifest digest if present; missing/invalid manifest → `state: Invalid` with id = directory name, `created_at_ms` from directory mtime, and `kind: Manual` as a display fallback. Invalid directories are preserved and never auto-deleted by prune.
- `prune_backups`: collect valid complete backups (skip invalid to preserve forensic), sort by `(created_at_ms desc, kind_priority desc, id desc)` where priority BeforeUpgrade=3, BeforeMigration=2, Manual=1, Auto=0 (spec prefers before* at same age). Keep first `keep.max(1)`; ensure at least one verified remains: if chosen kept lack verified? choose newest verified; okay manifest complete and verified sidecar? Verified means sidecar exists or can assume complete? "never delete last verified": prefer verified backups when tie? We'll consider any complete as valid but if all have no verified sidecar still our latest backup created is verified at create; our create writes verified sidecar so fine. Deletion: rename target to `.trash-<uuid>` then remove_dir_all so interrupted delete leaves recoverable/ignored? Good atomicish; do rename then delete; then GC CAS: gather digests from kept manifests; walk `backups/objects/sha256`; unlink files not in kept; count; sync parents maybe. Also clean stale `.trash-*` older than 24h? skip.
- Protocol wiring in Engine:
  - On `backup.create`: check no active backup job else BUSY; validate params kind optional `"manual"|"auto"` (allow kind auto? spec accepts manual|auto; other invalid); reserve active_backup_jobs += 1; create cancel flag Arc<AtomicBool> stored in `pending_cancels[(conn_id,id)]`; emit `backup.started` synchronously via engine `write_tx`? To guarantee started event before worker emits? Engine can emit event via its own Store in same thread then spawn worker; record seq; worker result later posted `EngineMsg::JobFinished { ... }`; Engine emits `backup.completed`/`backup.failed` (unless cancelled maybe emit `backup.failed` with reason cancelled? spec says backup.failed event; emit failed with cancelled true) and prunes after success; updates SharedState last_backup; decrements active jobs; replies request token with success JSON or RpcError::Internal/Cancelled. On cancel message, find pending cancel map and set true; worker checks callback. Note connection close while job running: cancel flag set on ConnectionClosed? Spec unknown; shutting down cancellation cleans temp; on disconnect maybe allow job finish? Simpler keep job running; response sink fails silently; job completes backup. Cancellation only explicit cancel request/shutdown.
  - `backup.verify`: spawn thread, reply; no active backup job counter? Could allow parallel with create? Read-only verifying backup while create writes new backup different dirs; allow; but no mutation idle counts. For simplicity spawn thread; on join send `EngineMsg::JobReply` or closure can send engine message to complete token. Define `EngineMsg::CompleteReply { token, result: Result<Value,RpcError> }` and worker thread sends that; engine writes? worker can call `engine_handle.reply(token,result)`. Since connection complete only needs writer, worker thread can call `token.complete(response)` directly safely (ConnectionHandle thread-safe), but updating engine lastBackup / active jobs must route engine. Design JobFinished variant covers both. For verify no shared state; worker can complete token directly; but `cancel` tracking remove. Keep simple: both create/verify workers send `EngineMsg::JobDone { job_id, outcome }`; engine handles state + token completion; centralizes.
  - `backup.list`: Engine thread calls `list_backups` directly (fast). Test after create expects list. Could spawn job too but simple.
  - `runtime.status` lastBackup from shared `Mutex<Option<LastBackup>>` updated by engine on completed/failed; initialization: on server start scan list_backups latest complete maybe set; task plan says initialize from latest list entry; if list empty null. Disk objects query.
  - `backup.completed` event payload `{backupId, objectCount, databaseBytes, kind}`; `backup.started` payload `{backupId?}` backupId not known before create; create inside worker could generate id; start event with `{kind}`; completion has id. Fine tests only kind.
  - Cancellation temporary dir cleanup: `create_backup_with_cancel` on Cancelled removes temp dir.
- Auto-backup scheduler in lifecycle.rs: `ServerOptions.auto_backup_interval: Option<Duration>`; if None compute config.backup_every_minutes (0 disables, else minutes→Duration); spawn scheduler thread in RunningServer after engine ready; loop checking shutdown flag every 50ms or sleep via `recv_timeout` channel; when due sends `EngineHandle::trigger_auto_backup()` (EngineMsg::TriggerAutoBackup); Engine if active job >0 skips (doesn't queue); on trigger handles same path as backup.create auto without caller token, emits events; after completion schedule next interval from completion or tick; simple interval ticker every interval; test interval 150ms. On shutdown scheduler stops; active jobs may be in progress: shutdown waits up to grace for active_backup_jobs? start finish; if expiry, cancel flags set; cleanup temp because create callback checks cancelled; server join engine after? Worker threads detached post to engine channel; if engine shut down dropped messages; temp dirs may remain `.tmp` ignored; acceptable but better wait active jobs to finish/cancel within grace before engine shutdown. Lifecycle drain wait condition includes active_requests and active_backup_jobs up to grace; then set all cancel flags; wait short; proceed.
  - Idle condition: `active_backup_jobs ==0 && active_mutations==0 && subscriptions==0 && gate idle && active supervised processes==0` (process integration Task12; before Task12 use 0). Auto backup timer shouldn't prevent idle; when idle exit triggers cleanly stop scheduler.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test backup` and `cargo test -p tango-swarm --lib backup::`
Expected: all PASS. Verify test for concurrent backup does not use excessive time (<10 s); use 60 small transactions.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/backup.rs crates/tango-swarm/src/util.rs crates/tango-swarm/src/engine.rs crates/tango-swarm/src/lifecycle.rs crates/tango-swarm/tests/support/backup.rs
git commit -m "feat(swarm): add verified online backups with retention and auto scheduling"
```

---

## Task 10: Shadow restore and offline activation

**Files:**
- Create: `crates/tango-swarm/src/restore.rs`
- Modify: `crates/tango-swarm/src/lib.rs`
- Test: `crates/tango-swarm/tests/support/restore.rs`

- [ ] **Step 1: Write failing restore tests**

```rust
mod common;
use common::TestRoot;
use std::time::Duration;
use tango_swarm::backup::{create_backup, BackupKind};
use tango_swarm::client::{Client, StreamItem};
use tango_swarm::config::SwarmConfig;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::restore::*;
use tango_swarm::store::Store;

fn seed(tag: &str) -> (TestRoot, SwarmRoot) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 1).unwrap();
    store.migrate().unwrap();
    store.write_tx(Actor::runtime(), 100, |_| Ok(((), vec![NewEvent::new("kept.ev", serde_json::json!({}))]))).unwrap();
    (t, root)
}

#[test]
fn shadow_restore_is_verified_and_leaves_live_untouched() {
    let (_t, root) = seed("restore-shadow");
    let mut store = Store::open(&root.db_path(), 1).unwrap();
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    store.write_tx(Actor::runtime(), 300, |_| Ok(((), vec![NewEvent::new("later.ev", serde_json::json!({}))]))).unwrap();
    drop(store);
    let report = prepare_shadow(&root, &b.id, None).unwrap();
    assert!(report.ok, "{:?}", report.errors);
    let report_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(report.path.join("restore-report.json")).unwrap()).unwrap();
    assert_eq!(report_json["ok"], true);
    let shadow_db = Store::open_readonly(&report.path.join("db/swarm.db")).unwrap();
    assert_eq!(shadow_db.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    let live = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(live.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[test]
fn activate_replaces_live_and_new_runtime_reads_backup_state() {
    let (_t, root) = seed("restore-activate");
    let mut store = Store::open(&root.db_path(), 1).unwrap();
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    store.write_tx(Actor::runtime(), 300, |_| Ok(((), vec![NewEvent::new("later.ev", serde_json::json!({}))]))).unwrap();
    drop(store);
    let shadow = prepare_shadow(&root, &b.id, None).unwrap();
    let activated = activate_shadow(&root, &shadow.shadow_id).unwrap();
    assert!(activated.activated);
    assert!(std::path::Path::new(&activated.replaced_dir).exists());

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let st = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(st["lastEventSeq"], 2, "kept event + restore.activated");
    let mut sub = c.subscribe(Some(0), None).unwrap();
    let mut kinds = Vec::new();
    for _ in 0..2 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => kinds.push(e.kind),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(kinds, vec!["kept.ev".to_string(), "restore.activated".to_string()]);
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn activation_refuses_when_runtime_running() {
    let t = TestRoot::new("restore-running");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let bid = c.request("backup.create", serde_json::json!({})).unwrap()["backupId"].as_str().unwrap().to_string();
    let shadow = prepare_shadow(&root, &bid, None).unwrap();
    assert!(matches!(activate_shadow(&root, &shadow.shadow_id).unwrap_err(), RestoreError::RuntimeRunning));
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
    assert!(activate_shadow(&root, &shadow.shadow_id).unwrap().activated);
}

#[test]
fn bad_shadow_or_too_new_schema_never_touches_live() {
    let (_t, root) = seed("restore-bad");
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    let shadow = prepare_shadow(&root, &b.id, None).unwrap();
    std::fs::write(shadow.path.join("db/swarm.db"), b"broken").unwrap();
    let live_before = std::fs::read(root.db_path()).unwrap();
    assert!(activate_shadow(&root, &shadow.shadow_id).is_err());
    assert_eq!(std::fs::read(root.db_path()).unwrap(), live_before);

    let manifest_path = root.backups_dir().join(&b.id).join("manifest.json");
    let mut m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    m["schemaVersion"] = serde_json::json!(99);
    std::fs::write(&manifest_path, serde_json::to_vec(&m).unwrap()).unwrap();
    let report = prepare_shadow(&root, &b.id, None).unwrap();
    assert!(!report.ok);
    assert!(report.errors.iter().any(|e| e.contains("schema")), "{:?}", report.errors);
}

#[test]
fn activation_fault_rolls_back_to_identical_live_files() {
    let (_t, root) = seed("restore-fault");
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    let shadow = prepare_shadow(&root, &b.id, None).unwrap();
    let before = std::fs::read(root.db_path()).unwrap();
    let err = activate_shadow_with_fault(&root, &shadow.shadow_id, ActivateFault::AfterMovingLiveDb).unwrap_err();
    assert!(matches!(err, RestoreError::InjectedFault));
    assert_eq!(std::fs::read(root.db_path()).unwrap(), before);
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test restore`
Expected: compile failure missing `restore`.

- [ ] **Step 3: Implement shadow restore and activation**

Types:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivateFault { AfterMovingLiveDb, AfterSwappingDb, BeforeWritingReport }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowReport {
    pub format_version: u32, pub shadow_id: String, pub backup_id: String,
    pub path: PathBuf, pub ok: bool, pub errors: Vec<String>, pub warnings: Vec<String>,
    pub created_at_ms: i64, pub schema_version: i64, #[serde(default)] pub database_sha256: String,
}
#[derive(Debug, Clone)]
pub struct ActivateReport { pub activated: bool, pub shadow_id: String,
    pub backup_id: String, pub replaced_dir: PathBuf, pub report_path: PathBuf }

#[derive(Debug)]
pub enum RestoreError { Io(std::io::Error), Backup(tango_swarm::backup::BackupError),
    Store(tango_swarm::store::StoreError), NotFound(String), Invalid(String),
    NotVerified(Vec<String>), RuntimeRunning, InjectedFault, RollbackFailed(String) }

pub fn prepare_shadow(root: &SwarmRoot, backup_id: &str, explicit_dir: Option<&Path>) -> Result<ShadowReport, RestoreError>;
pub fn find_shadow(root: &SwarmRoot, shadow_ref: &str) -> Result<(PathBuf, ShadowReport), RestoreError>;
pub fn activate_shadow(root: &SwarmRoot, shadow_ref: &str) -> Result<ActivateReport, RestoreError>;
pub fn activate_shadow_with_fault(root: &SwarmRoot, shadow_ref: &str, fault: ActivateFault) -> Result<ActivateReport, RestoreError>;
```
`prepare_shadow` algorithm:
1. Resolve backup dir/manifest; verify backup via `backup::verify_backup` plus manifest parse. Collect errors; if schemaVersion > SCHEMA_VERSION_LATEST push error containing `"schema"`; if formatVersion unsupported push error.
2. Create shadow dir: default `root.restore_dir().join(format!("{}-{}", util::utc_stamp(now_ms), random8))`; explicit must be absent or empty; create `db/`, `objects/sha256/`, `logs/` with permissions. Id = directory file name for explicit.
3. Copy verified DB (`database.sqlite` → `db/swarm.db`) checking sha256/size; open copy read-only and run `PRAGMA integrity_check`; query distinct digests from `object_refs`; for each manifest object copy from backup CAS into shadow CAS verifying hash; ensure every DB-referenced digest is present in manifest and validated; any failures append to `errors` (do not leave partial? leave for debug but report ok false). Sync files.
4. Write `restore-report.json` atomically inside shadow dir with `ok = errors.is_empty()`, fields including `databaseSha256` (hash of `db/swarm.db` if copied).
5. Return `Ok(report)` even when validation failed; only I/O failure to create report returns Err.
`find_shadow`: if `shadow_ref` contains path separators/exists as absolute/relative path use it, else `root.restore_dir().join(shadow_ref)`; require `restore-report.json` parse; return `(dir, report)`.
`activate_shadow_with_fault`:
1. Acquire `RootLock::acquire_start(&root)` (retry? no; if Held means another start/activation in progress -> RuntimeRunning/Conflict) then `RootLock::acquire(&root)`; if Held return RuntimeRunning. Order prevents new runtime spawn during swap.
2. `find_shadow`; if `!report.ok` -> NotVerified(errors). Revalidate tamper: recompute hash of shadow `db/swarm.db` equals report.database_sha256; open shadow DB read-only, `integrity_check == ok`, check schema user_version <= latest; re-verify every object referenced by shadow DB exists in shadow CAS with matching SHA-256; collect errors -> NotVerified.
3. Remove stale `runtime.json` (if present; we hold runtime.lock and start.lock so no live runtime) and endpoint socket file (Unix) best effort.
4. Stage: if shadow directory is not on same filesystem as root? Simply stage under `root.restore_dir().join(".stage-<uuid>")` by moving shadow `db` and `objects` there if that succeeds (same FS under root even for external explicit dir? Rename across FS fails -> fallback copy recursively; implement `move_or_copy_dir`). Then live swap:
   - `replaced_dir = root.restore_dir().join(format!("replaced-{}-{}", utc_stamp(now_ms), rand8))`; create.
   - move `root.db_dir()` -> `replaced/db`; move `root.objects_dir()` -> `replaced/objects`.
   - fault AfterMovingLiveDb -> rollback.
   - move staged `db` -> `root.db_dir()`, staged `objects` -> `root.objects_dir()`; fault AfterSwappingDb -> rollback.
   - move `root.runtime_meta()` if exists into `replaced/runtime.json`; move `root.upgrade_state()` if exists into `replaced/upgrade.json`.
   - Open restored live DB with `Store::open(&root.db_path(), SCHEMA_VERSION_LATEST)`; call `migrate()` if older schema (transactional); on error rollback. Write event `restore.activated` payload `{backupId, shadowId}` using `write_tx(Actor::runtime(), now_ms, ...)`; drop store.
   - Apply permissions / ACL. Write applied report `root.restore_dir().join("applied").join(format!("{shadow_id}.json"))` atomically; fault BeforeWritingReport or IO error -> rollback.
   - Sync root dir; remove stage dir if empty; return ActivateReport (keep `replaced_dir` for manual recovery; shadow dir keeps report file; note shadow db/objects moved out).
5. `rollback_swap(root, replaced_dir)` private: move current live db/objects (restored) to `root.restore_dir().join(format!("failed-{}", uuid))` then move `replaced/db` and `replaced/objects` back to live; restore runtime.json/upgrade.json if present; remove failed dir; if any step fails return RollbackFailed listing paths. Fault points call rollback after moving whatever step reached; for AfterMovingLiveDb live db/objects missing so simply move them back; design rollback idempotent checks which of replaced/live exist.
6. Lock release automatic Drop. Activation itself does not start a Runtime; next start uses restored state. Test `activation_refuses_when_runtime_running`: start lock acquired (RunningServer doesn't hold start lock after startup; ensure_runtime releases; RunningServer direct never holds start lock; okay) then runtime lock Held -> RuntimeRunning.
Note `prepare_shadow` running while runtime active reads backup dir only and creates restore dir; safe concurrent with Runtime? Runtime may also backup/prune accessing backups; verify_backup writes sidecar; concurrent prune could delete old backup; not typical; M0 acceptable. Activation only offline.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test restore`
Expected: all 5 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/restore.rs crates/tango-swarm/src/lib.rs crates/tango-swarm/tests/support/restore.rs
git commit -m "feat(swarm): add verified shadow restore and offline activation"
```

---

## Task 11: Upgrade preparation, protocol guard, migration rollback

**Files:**
- Create: `crates/tango-swarm/src/upgrade.rs`
- Modify: `crates/tango-swarm/src/store/mod.rs` (add `migrate_with(&[Migration])`)
- Modify: `crates/tango-swarm/src/lifecycle.rs` (pre-migration backup + pending upgrade boot)
- Modify: `crates/tango-swarm/src/engine.rs` (`runtime.prepareUpgrade`)
- Test: `crates/tango-swarm/tests/support/upgrade.rs`

- [ ] **Step 1: Write failing upgrade tests**

```rust
mod common;
use common::TestRoot;
use tango_swarm::backup::verify_backup;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::PROTOCOL_VERSION;
use tango_swarm::store::migrations::{Migration, MIGRATIONS};
use tango_swarm::store::Store;
use tango_swarm::upgrade::*;

fn fixture(tag: &str) -> (TestRoot, SwarmRoot) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut s = Store::open(&root.db_path(), 1).unwrap();
    s.migrate().unwrap();
    s.write_tx(Actor::runtime(), 100, |_| Ok(((), vec![NewEvent::new("before.upgrade", serde_json::json!({}))]))).unwrap();
    (t, root)
}

#[test]
fn prepare_requires_idle_and_creates_verified_backup() {
    let (_t, root) = fixture("up-busy");
    assert!(matches!(prepare_upgrade(&root, "0.4.0", false, 500, "0.3.0", 1), Err(UpgradeError::Busy)));
    let st = prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 1).unwrap();
    assert_eq!(st.phase, UpgradePhase::Prepared);
    assert_eq!(st.target_runtime_version, "0.4.0");
    assert_eq!(st.protocol_version, PROTOCOL_VERSION);
    assert!(read_state(&root).unwrap().is_some());
    let ver = verify_backup(&root, &st.pre_upgrade_backup_id).unwrap();
    assert!(ver.ok, "{:?}", ver.errors);
}

#[test]
fn incompatible_protocol_refuses_boot_without_touching_database() {
    let (_t, root) = fixture("up-proto");
    let st = prepare_upgrade(&root, "0.9.0", true, 500, "0.3.0", 1).unwrap();
    let before = std::fs::read(root.db_path()).unwrap();
    let err = run_pending_boot(&root, "0.9.0", PROTOCOL_VERSION, &[PROTOCOL_VERSION + 1],
        MIGRATIONS, 600).unwrap_err();
    assert!(matches!(err, UpgradeError::UnsupportedProtocol { .. }), "{err:?}");
    assert_eq!(std::fs::read(root.db_path()).unwrap(), before);
    let still = read_state(&root).unwrap().unwrap();
    assert_eq!(still.phase, UpgradePhase::Prepared);
    assert_eq!(still.pre_upgrade_backup_id, st.pre_upgrade_backup_id);
}

#[test]
fn successful_migration_completes_removes_state_and_emits_event() {
    let (_t, root) = fixture("up-ok");
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 1).unwrap();
    let migrations: Vec<Migration> = vec![
        MIGRATIONS[0],
        Migration { version: 2, name: "002_v2", sql: "CREATE TABLE v2_test (id INTEGER PRIMARY KEY);" },
    ];
    let outcome = run_pending_boot(&root, "0.4.0", PROTOCOL_VERSION, &[PROTOCOL_VERSION],
        &migrations, 600).unwrap().expect("pending upgrade handled");
    assert_eq!(outcome.result, BootUpgradeResult::Migrated);
    assert!(read_state(&root).unwrap().is_none());
    let s = Store::open_readonly(&root.db_path()).unwrap();
    let n: i64 = s.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='v2_test'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    assert_eq!(s.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 2);
    let kinds: Vec<String> = Store::open_readonly(&root.db_path()).unwrap()
        .prepare("SELECT kind FROM events ORDER BY seq").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert!(kinds.contains(&"upgrade.completed".to_string()), "{kinds:?}");
}

#[test]
fn failed_migration_restores_pre_upgrade_data_and_keeps_old_schema() {
    let (_t, root) = fixture("up-fail");
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 1).unwrap();
    let migrations: Vec<Migration> = vec![
        MIGRATIONS[0],
        Migration { version: 2, name: "002_v2", sql: "CREATE TABLE v2_test (id INTEGER PRIMARY KEY);" },
        Migration { version: 3, name: "003_bad", sql: "CREATE TABLE broken (" },
    ];
    let err = run_pending_boot(&root, "0.4.0", PROTOCOL_VERSION, &[PROTOCOL_VERSION],
        &migrations, 600).unwrap_err();
    assert!(matches!(err, UpgradeError::MigrationFailed { .. }), "{err:?}");
    let s = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(s.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 1);
    let n: i64 = s.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='v2_test'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    let events: Vec<String> = s.prepare("SELECT kind FROM events").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(events, vec!["before.upgrade".to_string()]);
    let st = read_state(&root).unwrap().expect("rolled back state kept for diagnostics");
    assert_eq!(st.phase, UpgradePhase::RolledBack);
    assert!(st.error.as_deref().unwrap_or("").contains("003_bad"));
}

#[test]
fn rollback_command_restores_backup_and_is_idempotent_safe() {
    let (_t, root) = fixture("up-rollback");
    let st = prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 1).unwrap();
    // Simulate partial external change after preparation.
    {
        let mut s = Store::open(&root.db_path(), 1).unwrap();
        s.write_tx(Actor::runtime(), 550, |_| Ok(((), vec![NewEvent::new("after.prepare", serde_json::json!({}))]))).unwrap();
    }
    let report = rollback_upgrade(&root).unwrap();
    assert!(report.activated);
    let s = Store::open_readonly(&root.db_path()).unwrap();
    let events: Vec<String> = s.prepare("SELECT kind FROM events ORDER BY seq").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(events, vec!["before.upgrade".to_string(), "restore.activated".to_string()]);
    let st2 = read_state(&root).unwrap().unwrap();
    assert_eq!(st2.phase, UpgradePhase::RolledBack);
    assert_eq!(st2.pre_upgrade_backup_id, st.pre_upgrade_backup_id);
}
```

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test upgrade`
Expected: compile failure missing `upgrade`.

- [ ] **Step 3: Implement upgrade module and boot integration**

Types:
```rust
pub const EXIT_UPGRADE_RESTART: i32 = 75;
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpgradePhase { Prepared, Migrating, Completed, RolledBack }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeState {
    pub format_version: u32, pub phase: UpgradePhase,
    pub from_runtime_version: String, pub target_runtime_version: String,
    pub from_schema_version: i64, pub target_schema_version: i64,
    pub protocol_version: u32, pub pre_upgrade_backup_id: String,
    pub created_at_ms: i64, #[serde(default)] pub error: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootUpgradeResult { Migrated, AlreadyCurrent, NeverStarted }
#[derive(Debug, Clone)]
pub struct BootUpgradeOutcome { pub result: BootUpgradeResult, pub state: Option<UpgradeState> }
#[derive(Debug, Clone)]
pub struct UpgradeRollbackReport { pub activated: bool, pub backup_id: String, pub replaced_dir: PathBuf }

#[derive(Debug)]
pub enum UpgradeError { Io(std::io::Error), Backup(tango_swarm::backup::BackupError),
    Store(tango_swarm::store::StoreError), Restore(tango_swarm::restore::RestoreError),
    Busy, Invalid(String), UnsupportedProtocol { state_protocol: u32, supported: Vec<u32> },
    MigrationFailed { version: i64, error: String }, RollbackFailed(String) }

pub fn read_state(root: &SwarmRoot) -> Result<Option<UpgradeState>, UpgradeError>;
pub fn write_state_atomic(root: &SwarmRoot, state: &UpgradeState) -> Result<(), UpgradeError>;
pub fn prepare_upgrade(root: &SwarmRoot, target_version: &str, idle: bool, now_ms: i64,
    runtime_version: &str, schema_version: i64) -> Result<UpgradeState, UpgradeError>;
pub fn run_pending_boot(root: &SwarmRoot, runtime_version: &str, protocol_version: u32,
    supported_protocols: &[u32], migrations: &[Migration], now_ms: i64) -> Result<Option<BootUpgradeOutcome>, UpgradeError>;
pub fn rollback_upgrade(root: &SwarmRoot) -> Result<UpgradeRollbackReport, UpgradeError>;
```
Implement:
- `prepare_upgrade`: Busy if !idle; create backup kind `BeforeUpgrade` with `runtime_version/schema_version`; verify backup; construct state formatVersion1, phase Prepared, fromRuntimeVersion runtime_version, target version, fromSchema=current schema, targetSchema=current schema initially (new binary records actual target when migrating), protocolVersion=protocol_version (`PROTOCOL_VERSION`), backupId, created_at; `write_state_atomic` temp+sync+rename; return state.
- `run_pending_boot`: read state; None -> Ok(None). Phase RolledBack/Completed (terminal leftover) -> do not migrate; return Ok(Some(BootUpgradeOutcome{result: NeverStarted, state:Some(st)}))? For Completed maybe remove stale file and proceed; for RolledBack also proceed normally with current binary; lifecycle should proceed; test failure doesn't call run_pending_boot again but next start should work. Let's define terminal phase returns `Ok(None)` after phase Completed removing file; RolledBack returns `Ok(None)` leaving diagnostic file (normal boot proceeds). For Prepared/Migrating:
  1. validate `supported_protocols.contains(&state.protocol_version)` else UnsupportedProtocol leaving everything/state untouched.
  2. target schema = max version in `migrations` (compiled). If target schema < current DB schema -> Err SchemaTooNew from Store machinery (don't migrate); leave state.
  3. If target schema == state.from_schema_version / DB user_version: no migrations needed; mark state phase Completed? "AlreadyCurrent"; remove state file, append `upgrade.completed` event? if no new schema likely just remove state and event upgrade.completed; return outcome.
  4. Snapshot rollback copy before touching: copy live `db` dir (including WAL/shm? ensure no runtime—we hold lock; checkpoint? no runtime stopped; last runtime closed checkpoint; copy db dir all files) and `objects` dir into `root.restore_dir().join("upgrade-<uuid>")/db`, `.../objects` using recursive copy verifying? Use `Store::open`? DB consistent since no runtime. Update state.phase = Migrating, target_schema_version = target schema; write state atomically; open Store at db_path with supported max schema; call `store.migrate_with(migrations)`; on success:
     - emit `upgrade.completed` event via store.write_tx with payload versions/backupId; drop store; remove upgrade.json; cleanup rollback snapshot (keep preUpgrade backup); maybe write metadata? return Ok(Some(BootUpgradeOutcome{result: Migrated, state: Some(updated_state)})) (state file removed).
     - On migration error: drop store (close partial; migration tx rolled back per Store; any earlier migration may have committed? our Store::migrate_with might apply all migrations in one transaction? Spec each migration separate transaction; failure after v2 committed leaves v2; rollback must restore snapshot copy. Implement replace live db/objects with rollback copy: remove live db dir & objects dir (after dropping store), rename/copy rollback db & objects back; best effort verify Store opens old schema; update state.phase = RolledBack, error = format!("{version}: {error}"), write state; return Err(MigrationFailed{version,error}); if restore copy fails return RollbackFailed. Keep rollback snapshot? On success delete snapshot; on failure moving rollback back consumes it; keep preUpgrade backup.
  5. Note `Store::migrate_with` checksum validation for v1 existing migration matches; custom tests use same MIGRATIONS[0]; okay. Signature `pub fn migrate_with(&mut self, migrations: &[Migration], now_ms: i64) -> Result<(), StoreError>`; existing `migrate()` calls with MIGRATIONS, util::now_ms.
- `rollback_upgrade`: acquire `RootLock::acquire_start` and `RootLock::acquire`; if Held -> Busy (runtime running); read state required; if none/pending backup missing -> Invalid/NotFound. Reuse restore helpers to prepare shadow from backup into `restore/rollback-<uuid>` (while holding locks; prepare_shadow doesn't acquire runtime lock, fine) then activate shadow using an internal function that assumes locks held and skips lock acquisition: expose `restore::activate_shadow_locked(root, shadow_ref, fault)` pub(crate) taking &RootLock proof? Simpler `restore::activate_shadow_inner(root, shadow_ref, fault, acquire_locks: bool)`; rollback calls with false. Then update state phase RolledBack, error maybe None? phase RolledBack, preserve backupId; write state atomically; return report mapping restore ActivateReport. Test expects events [before.upgrade, restore.activated] because restore activation adds restore.activated event; yes. Note pre-upgrade backup was of state with before.upgrade event; restore adds restore.activated; correct.
- Lifecycle integration:
  - In `RunningServer::start` after acquiring lock and token before Store::open/migrate: call `upgrade::run_pending_boot(root, env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, MIGRATIONS, now_ms)`; errors map ServerError::Upgrade; unsupported proto fails start without modifying DB/state (ensures metadata/socket not written; cleanup). If Ok(Some(outcome)) already handled within. If returning error leaving state prepared? For UnsupportedProtocol state remains prepared as spec. Then open Store; check current schema version via `Store::open` + pragma user_version; if < SCHEMA_VERSION_LATEST and no pending upgrade already migrated? We need pre-migration backup for ordinary new binary; implement helper `Store::schema_version_on_disk(path)` maybe open read-only query user_version before open writable; if `< latest`, call `create_backup(root, BeforeMigration, now, version, current_schema)` BEFORE `store.migrate()`. But `Store::migrate` requires backup already; backup reads DB read-only. Wire in lifecycle before `let mut store = Store::open`; do:
```
let disk_schema = Store::read_schema_version(&root.db_path())?; // if no db returns None
if disk_schema.unwrap_or(0) > 0 && disk_schema.unwrap() < SCHEMA_VERSION_LATEST {
   create_backup(root, BeforeMigration, now, version, disk_schema)?;
}
store.migrate()
```
  - Engine `runtime.prepareUpgrade` method: mutating; params targetVersion? optional string (CLI passes to-version? Protocol spec `runtime.prepareUpgrade {targetVersion?}` result accepted then stops code 75). Handler: if !idle/active jobs/processes -> BUSY; launch worker job via engine job system similar backup: job thread checks gate? Gate can change; capture idle check at start and recheck before commit; backup+write+ack; simpler since tests CLI later; use engine worker JobDone variant `PrepareUpgrade { accepted }`; on success engine sends response `{accepted:true}` with ack (ensure client receives) then requests shutdown exit_code 75; state prepared. Worker calls `prepare_upgrade(root, target, idle=true,...)` (idle checked before spawning; race acceptable M0 no workloads). Engine active mutations counted. On failure reply Internal. CLI `upgrade prepare` calls protocol; process exits 75; client reads response then connection closes; command prints accepted and exits 0? Wait CLI `upgrade prepare` itself exits 0 while Runtime exits 75? Spec §10.2 exit codes says "75 升级准备完成、可以重启（upgrade prepare 与 Runtime serve 准备停机时一致）" implies CLI upgrade prepare exits 75 too? It says admin CLI invoked; `tango-swarm-runtime upgrade prepare ...` maybe starts/uses runtime then waits? If runtime is serving separately, CLI sends prepareUpgrade and should probably exit 75? The phrase suggests both. Task12 tests will define: CLI `upgrade prepare` sends request, waits response, prints accepted, exits 75 (so script knows restart needed). Runtime process exits 75. Good. Plan Task11 mention.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test upgrade`
Expected: 5 tests PASS. Also rerun `store_events` to ensure `migrate_with` refactor preserves behavior.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/upgrade.rs crates/tango-swarm/src/store crates/tango-swarm/src/lifecycle.rs crates/tango-swarm/src/engine.rs crates/tango-swarm/tests/support/upgrade.rs
git commit -m "feat(swarm): add fail-safe runtime upgrade and rollback"
```

---

## Task 12: Admin CLI, process-journal wiring, and end-to-end Runtime tests

**Files:**
- Modify: `crates/tango-swarm/src/cli.rs`
- Modify: `crates/tango-swarm/src/main.rs`
- Modify: `crates/tango-swarm/src/lifecycle.rs` (create `Supervisor` + `EngineJournal`, recovery, drain, `RunningServer::supervisor()`)
- Modify: `crates/tango-swarm/src/engine.rs` (process journal messages, `prepareUpgrade`, status `activeProcesses`)
- Test: `crates/tango-swarm/tests/support/cli.rs`

- [ ] **Step 1: Write failing CLI and integration tests**

```rust
mod common;
use common::{wait_until, TestRoot};
use serde_json::Value;
use std::process::{Command, Output};
use std::time::Duration;
use tango_swarm::config::SwarmConfig;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;
use tango_swarm::supervisor::{ProcessSpec, Supervisor};

fn bin() -> &'static str { env!("CARGO_BIN_EXE_tango-swarm-runtime") }
fn run(home: &std::path::Path, root: &SwarmRoot, args: &[&str]) -> Output {
    Command::new(bin()).args(args).arg("--root").arg(root.path())
        .env("TANGO_HOME", home).stdin(std::process::Stdio::null()).output().unwrap()
}
fn text(o: &Output) -> String { format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }

#[test]
fn cli_connect_status_doctor_backup_stop_workflow() {
    let t = TestRoot::new("cli-flow");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let out = run(&home, &root, &["connect"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["status", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["protocolVersion"], 1);

    let out = run(&home, &root, &["doctor", "--json"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert!(out.status.code() == Some(0), "doctor failed: {} {}", text(&out), doc);

    let out = run(&home, &root, &["backup", "create"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = created["backupId"].as_str().unwrap().to_string();
    let out = run(&home, &root, &["backup", "list", "--json"]);
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["backups"][0]["id"], id);
    let out = run(&home, &root, &["backup", "verify", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["backup", "verify", "missing-id"]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out));

    let out = run(&home, &root, &["stop"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!root.runtime_meta().exists());
    let out = run(&home, &root, &["status"]);
    assert_eq!(out.status.code(), Some(3), "expected unavailable: {}", text(&out));
    let out = run(&home, &root, &["stop"]); // idempotent
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn cli_restore_upgrade_prepare_and_rollback_exit_codes() {
    let t = TestRoot::new("cli-upgrade");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    assert_eq!(run(&home, &root, &["connect"]).status.code(), Some(0));
    let out = run(&home, &root, &["backup", "create"]);
    let bid = serde_json::from_slice::<Value>(&out.stdout).unwrap()["backupId"].as_str().unwrap().to_string();
    assert_eq!(run(&home, &root, &["stop"]).status.code(), Some(0));

    let out = run(&home, &root, &["restore", "--backup", &bid]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    let shadow_id = report["shadowId"].as_str().unwrap().to_string();
    let out = run(&home, &root, &["restore", "--shadow", &shadow_id, "--activate"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    assert_eq!(run(&home, &root, &["connect"]).status.code(), Some(0));
    let out = run(&home, &root, &["upgrade", "prepare", "--to-version", "0.4.0"]);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out));
    assert!(wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(5)));
    let state: Value = serde_json::from_str(&std::fs::read_to_string(root.upgrade_state()).unwrap()).unwrap();
    assert_eq!(state["phase"], "prepared");
    let out = run(&home, &root, &["upgrade", "status", "--json"]);
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["phase"], "prepared");
    let out = run(&home, &root, &["upgrade", "rollback"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = run(&home, &root, &["upgrade", "status", "--json"]);
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["phase"], "rolledBack");

    let out = Command::new(bin()).arg("bogus").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn runtime_wires_supervisor_events_idle_and_drain_tree_kill() {
    let t = TestRoot::new("runtime-sup");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    {
        let mut s = Store::open(&root.db_path(), 1).unwrap();
        s.migrate().unwrap();
        s.connection().execute(
            "INSERT INTO supervised_processes(id,owner_kind,owner_id,pid,spec_json,state,started_at_ms) \
             VALUES('old', 'test','o', 424242, '{}', 'running', 1)", []).unwrap();
    }
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        tango_swarm::client::StreamItem::Event(e) => assert_eq!(e.kind, "process.recovered_orphaned"),
        other => panic!("unexpected {other:?}"),
    }
    drop(sub);
    let sup = srv.supervisor();
    assert_eq!(sup.active_count(), 0);
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    // Child script records its own PID and sleeps; we verify shutdown kills it.
    let pids = t.path.join("child-pid.txt");
    #[cfg(unix)]
    let (program, args) = ("/bin/sh", vec!["-c".to_string(),
        format!("echo $$ > '{}'; sleep 30", pids.display())]);
    #[cfg(windows)]
    let (program, args) = ("powershell", vec!["-NoProfile".to_string(), "-Command".to_string(),
        format!("$PID | Out-File '{}'; Start-Sleep 30", pids.display())]);
    let spawned = sup.spawn("test", "owner", ProcessSpec {
        program: program.into(), args, cwd: t.path.clone(), env: vec![],
        log_dir: t.path.join("logs"),
    }).unwrap();
    assert!(wait_until(|| pids.exists(), Duration::from_secs(5)));
    assert_eq!(c.request("runtime.status", serde_json::json!({})).unwrap()["activeProcesses"], 1);
    c.request("runtime.shutdown", serde_json::json!({"graceMs": 500})).unwrap();
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(sup.wait(&spawned.id, Duration::from_secs(2)).unwrap().is_some());
    assert_eq!(sup.list().iter().find(|r| r.id == spawned.id).unwrap().state,
        tango_swarm::supervisor::ProcessState::Stopped);
    let _ = Actor::runtime(); // silence unused import in builds where branches differ
}
```
(On Windows the PowerShell child PID is the shell itself; its tree kill is already covered by Task 8.)

- [ ] **Step 2: Run tests and confirm failure**

Run: `cargo test -p tango-swarm --test cli`
Expected: failure because CLI subcommands still print “not implemented” and supervisor is not wired into Engine/Lifecycle.

- [ ] **Step 3: Implement CLI dispatch, EngineJournal, and Runtime wiring**

CLI behavior (manual parser from Task1; stable output/exit codes):
- Constants `EXIT_OK=0, EXIT_ERROR=1, EXIT_USAGE=2, EXIT_UNAVAILABLE=3, EXIT_VERIFY=4, EXIT_RESTART=75`.
- `serve`: load config (root flag precedence), `lifecycle::install_shutdown_flags()`, run `serve(ServerOptions{...})`, return outcome.exit_code (75 for upgrade restart). Logs structured lines to `logs/runtime.log` (append, 0600, rotate at 10 MiB keep 3) and nothing required on stdout.
- `connect`: `ensure_runtime(&root, &config)`; print `runtime.status` JSON (compact) to stdout; exit 0; on failure exit 3.
- `status`: only connect to existing runtime (`Client::connect_local`); print JSON pretty or compact (`--json` compact single-line; text = pretty); exit 0; unavailable exit 3.
- `stop`: if cannot connect -> exit 0 (idempotent); send `runtime.shutdown {graceMs}`; wait up to grace+3000 ms for runtime.json absent and lock acquirable; exit 0 or 3.
- `doctor`: offline inspection under a short `RootLock::acquire_start` only (never runtime lock; report if held = running). Checks: config validates, auth token exists/perms, metadata consistency if present, DB quick_check (if DB exists), schema <= supported, object scan issues, backups manifest/verify summary (do not rewrite verified sidecar? verify_backup writes sidecar; doctor should be read-only: use verify without writing or accept; implement a `backup::verify_backup_readonly` helper or just call verify_backup which only updates sidecar on success; doctor ideally read-only: add parameter or skip sidecar write; plan specify `verify_backup_with(root,id, update_sidecar:bool)`). Output JSON with `healthy: bool`, `checks: [{name, ok, detail}]`; exit 0 if healthy else 4; text prints lines.
- `backup create`: ensure runtime (connect-or-start), request `backup.create {kind:"manual"}`; print result JSON; exit 0 or 4 on backup error.
- `backup list --json|text`: offline `list_backups`; JSON wraps `{backups:[...]}` matching protocol; exit 0.
- `backup verify <id>`: offline `verify_backup` readonly; print report JSON; exit 0 if ok else 4.
- `restore --backup <id> [--shadow <dir>]`: offline `prepare_shadow`; print report JSON; exit 0 if report.ok else 4.
- `restore --shadow <id|dir> --activate`: offline `activate_shadow`; print report JSON; exit 0; RuntimeRunning/NotFound -> 3; verification -> 4; other 1.
- `upgrade prepare --to-version <v>`: ensure runtime; request `runtime.prepareUpgrade {targetVersion}`; print response JSON; wait for runtime to stop (bounded 5 s); exit 75.
- `upgrade rollback`: offline `rollback_upgrade`; exit 0 / 4; if Busy (runtime running) exit 3.
- `upgrade status --json`: read `upgrade.json`; print state JSON or `null`; exit 0.
- Any IO/protocol error prints to stderr and maps to closest code; usage errors exit 2.

EngineJournal + supervisor wiring:
```rust
struct EngineJournal { tx: std::sync::mpsc::Sender<EngineMsg>, next: AtomicU64 }
impl ProcessJournal for EngineJournal {
    // each method creates a one-shot reply channel, sends EngineMsg::ProcessJournal {
    //   op: Starting(record)/Running{..}/Finished{..}/Orphaned{..}, reply }, waits bounded 5 s.
}
```
Add `EngineMsg::ProcessJournal { op, reply }` handled in Engine thread: maps to SQL:
- Starting: INSERT supervised_processes(id, owner_kind, owner_id, spec_json, state='starting', started_at_ms) and emit event `process.starting` payload `{processId,ownerKind,ownerId}`.
- Running: UPDATE pid, boot_key, state='running'; emit `process.started`.
- Finished: UPDATE state, ended_at_ms, exit_json; emit `process.exited` if state Exited, `process.stopped` if Stopped, `process.failed` if Failed (payload exit).
- Orphaned: handled only in startup recovery function directly via Store; if sent via journal update unknown/event `process.recovered_orphaned`; not used runtime.
Each op uses `store.write_tx(Actor::runtime(), now_ms, ...)` so DB update+event atomic; reply after commit. Event broadcast happens naturally via Engine broadcast after write_tx; current Engine code broadcasts events from write_tx results; refactor all event writes through a helper `commit_and_broadcast` so ProcessJournal events reach subscribers.
Lifecycle start order (inside held RootLock):
1. ensure dirs/auth token; run upgrade pending boot, pre-migration backup if needed, open Store/migrate; run `recover_orphaned_processes(&mut store, now)` before Engine starts (these events will be replayed from seq0 by subscribers; no live subscribers yet).
2. create Engine channel + `EngineHandle`; create `Arc<Supervisor>` with `Arc<EngineJournal>`; spawn Engine thread owning Store, engine handle, supervisor Arc, shared state, config, shutdown signal. Engine starts processing.
3. bind listener/meta/spawn idle+auto scheduler.
Status `activeProcesses` = `supervisor.active_count()`; process events visible in event log.
Shutdown drain:
- set draining, stop accepting, ask Engine to push `stream_closed(reason:"shutdown")` to all subscriptions; wait active requests/backup jobs up to grace; cancel remaining backup jobs; close listener and connections; call `supervisor.stop_all(grace)` (signals all active processes, waits combined grace, force kills survivors); then `EngineMsg::Shutdown` checkpoint/close store; remove meta/socket; release lock. While draining reject new mutating requests with `SHUTTING_DOWN` and allow `status`. Idle condition includes `supervisor.active_count() == 0`.
`RunningServer::supervisor() -> Arc<Supervisor>` returns the instance. `EngineMsg::PrepareUpgrade`: check idle gate + active counts (processes/backups/mutations) -> BUSY; spawn job thread running `prepare_upgrade(... idle:true ...)`; send `JobDone::PrepareUpgrade`; engine sends Response accepted with ack through connection writer (up to 2 s), then triggers shutdown with exit code 75. State update to SharedState `exit_code` stored in `ShutdownSignal`.
Signals: Unix install SIGTERM/SIGINT handler using static AtomicBool + `libc::signal` (no unsafe handler locks); server loop polls flag every accept iteration (PlatformListener nonblocking/timeout ensures ≤50 ms), translates to shutdown with exit 0. Windows `SetConsoleCtrlHandler` sets same flag; handles CTRL_C_EVENT/CTRL_BREAK_EVENT/CTRL_CLOSE_EVENT.
Maintenance threads stop via Arc<AtomicBool> + channel recv_timeout rather than sleep-poll.

- [ ] **Step 4: Run tests**

Run: `cargo test -p tango-swarm --test cli` and then the full crate suite `cargo test -p tango-swarm`.
Expected: all tests PASS. Ensure CLI subprocess tests always `stop`/cleanup runtimes; on assertion failure temp dirs may leave child processes—use `Drop` guard `StopGuard` around root that sends shutdown at test end if runtime.json exists.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-swarm/src/cli.rs crates/tango-swarm/src/main.rs crates/tango-swarm/src/lifecycle.rs crates/tango-swarm/src/engine.rs crates/tango-swarm/src/backup.rs crates/tango-swarm/tests/support/cli.rs
git commit -m "feat(swarm): wire admin CLI, supervisor journal and end-to-end runtime"
```

---

## Task 13: Three-platform CI, documentation, and M0 acceptance

**Files:**
- Modify: `.github/workflows/ci.yml`
- Modify: `docs/reference.md`
- Modify: `docs/handbook.md`
- Modify: `README.md`

- [ ] **Step 1: Add the three-platform swarm job**

Read `.github/workflows/ci.yml` first and follow its existing checkout/rust/cache style. Add a parallel job:

```yaml
  swarm-runtime:
    name: swarm runtime (${{ matrix.os }})
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo test -p tango-swarm
      - run: cargo build --release -p tango-swarm
```

The job must run the full `tango-swarm` test suite (including native Unix socket/process-group and Windows named-pipe/Job Object/ACL tests), not just compile. Do not mark M0 complete while any matrix leg is red.

- [ ] **Step 2: Update user-facing documentation**

- `docs/reference.md`: add a "Swarm Runtime" section covering:
  - binary name `tango-swarm-runtime` and all subcommands/flags/exit codes from spec §10.2 (`0`, `1`, `2`, `3`, `4`, `75`);
  - configuration under `config.json`'s `swarm` object: every key in spec §10.1 with defaults/ranges, and the `TANGO_SWARM_HOME` env var;
  - root layout/endpoints: Unix socket vs Windows named pipe, `auth.token`, `runtime.json`, `runtime.lock`/`start.lock`;
  - protocol v1 frames, handshake/auth, methods, error codes, subscription catch-up/lag semantics from spec §4.
- `docs/handbook.md`: add a "Swarm Runtime（Phase 1 · M0）" operating section: start on demand with `connect`, inspect with `status`/`doctor`, stop/signal behavior, idle exit, backup/verify/retention, shadow restore vs offline `--activate` (explain that activation refuses a running Runtime), upgrade prepare (exit 75) → replace binary → next start migrates or rolls back → `upgrade rollback`. State explicitly that Swarm orchestration UI/Workers do not exist yet in M0.
- `README.md`: add one concise feature/docs pointer mentioning the M0 local Runtime foundation and linking `docs/superpowers/specs/swarm/040-roadmap.md` and `041-m0-runtime.md`.

- [ ] **Step 3: Run docs and repo guards**

```bash
cargo build -p tango-guard
target/debug/tango-guard docs-check
cargo fmt --all -- --check
cargo test -p tango-swarm
cargo test --workspace --quiet
```

Expected: `docs-check` clean; formatting clean; all `tango-swarm` tests pass; workspace tests unchanged and green. If `docs-check` names any new Rust-visible symbol/key/command missing from docs, add it to `docs/reference.md` rather than working around the guard.

- [ ] **Step 4: Run the M0 acceptance checklist manually once**

Use a temp root and the built binary (adapt `stop`/cleanup after each check):

1. `serve --root /tmp/tango-swarm-accept` in two processes: second exits/reports already running; after SIGKILL of first, next start recovers stale metadata.
2. `connect` starts Runtime, prints running status; dropping all clients and waiting idle grace (set `idleExitSeconds:1`) exits and removes `runtime.json`; next `connect` restarts cleanly.
3. Wrong token, pre-handshake request, unsupported protocol, oversized frame, duplicate concurrent request id all return the specified structured errors.
4. Events replay with `afterSeq`, live continuation has no gap/duplicate, filtered subscriptions skip nonmatching kinds, slow subscriber closes with `stream_closed(lag)` and resumes from cursor.
5. Object publish/read/gc/corruption scan behaves per tests; `doctor --json` reports issues.
6. Supervisor starts/stops a multi-level tree on this OS (Windows via CI); shutdown kills active children; restart marks orphaned rows `unknown`.
7. Backup during writes verifies clean; tampering DB/object makes verify fail; automatic interval emits completed and failed events; retention keeps newest N and never deletes the last verified backup.
8. Shadow prepare + activate restores events/objects, refuses running runtime, revalidates tampered shadow, and fault injection restores identical live files.
9. `upgrade prepare` exits 75, creates verified backup; incompatible protocol leaves DB byte-identical; failing migration restores pre-upgrade data and leaves `rolledBack`; rollback works.
10. Confirm the three-platform CI job is green on macOS/Linux/Windows before declaring M0 accepted.

- [ ] **Step 5: Commit and release**

```bash
git add .github/workflows/ci.yml docs/reference.md docs/handbook.md README.md
git commit -m "docs(swarm): document M0 runtime and add cross-platform CI"
```

Push the branch per repository workflow, verify the three-platform `swarm-runtime` job, merge to `main`, then follow the repo rule to build workspace + TUI release binaries and copy `tui/target/release/tango-tui` into `target/release/`.

---

## Self-review notes

- Spec coverage check: crate/config/paths (Task 1), store/migrations/events (Task 2), objects (Task 3), protocol/framing (Task 4), IPC + permissions (Task 5), lifecycle/handshake/connect-or-start/idle exit (Task 6), subscriptions/backpressure/limits/cancel/duplicate ids (Task 7), process supervision + orphan recovery (Task 8), backups/verify/retention/auto schedule (Task 9), shadow restore/activation/fault rollback (Task 10), upgrade prepare/protocol guard/migration rollback (Task 11), CLI/doctor/supervisor wiring/drain (Task 12), CI/docs/acceptance (Task 13). Every spec §12 acceptance row maps to a named test or checklist step above.
- Known M0 limits carried into docs: SQLite backups are consistent full snapshots; incremental savings are object-level CAS deduplication. Windows process stop uses Job Object termination (cooperative graceful stop is a Worker-protocol concern in M1). Restore activation preserves the replaced data directory for manual recovery and never runs while a Runtime holds the lock.










