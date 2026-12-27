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
    let mut s = Store::open(&root.db_path(), 3).unwrap();
    // Simulate a pre-upgrade database frozen at schema v3 using the historical migrations.
    s.migrate_with(&MIGRATIONS[..3]).unwrap();
    assert_eq!(s.schema_version().unwrap(), 3);
    s.write_tx(Actor::runtime(), 100, |_| {
        Ok((
            (),
            vec![NewEvent::new(
                "before.upgrade",
                serde_json::json!({}),
            )],
        ))
    })
    .unwrap();
    (t, root)
}

#[test]
fn prepare_requires_idle_and_creates_verified_backup() {
    let (_t, root) = fixture("up-busy");
    assert!(matches!(
        prepare_upgrade(&root, "0.4.0", false, 500, "0.3.0", 3),
        Err(UpgradeError::Busy)
    ));
    let st = prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 3).unwrap();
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
    let st = prepare_upgrade(&root, "0.9.0", true, 500, "0.3.0", 3).unwrap();
    let before = std::fs::read(root.db_path()).unwrap();
    let err = run_pending_boot(
        &root,
        "0.9.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION + 1],
        MIGRATIONS,
        600,
    )
    .unwrap_err();
    assert!(
        matches!(err, UpgradeError::UnsupportedProtocol { .. }),
        "{err:?}"
    );
    assert_eq!(std::fs::read(root.db_path()).unwrap(), before);
    let still = read_state(&root).unwrap().unwrap();
    assert_eq!(still.phase, UpgradePhase::Prepared);
    assert_eq!(still.pre_upgrade_backup_id, st.pre_upgrade_backup_id);
}

#[test]
fn successful_migration_completes_removes_state_and_emits_event() {
    let (_t, root) = fixture("up-ok");
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 3).unwrap();
    let migrations: Vec<Migration> = vec![
        MIGRATIONS[0],
        MIGRATIONS[1],
        MIGRATIONS[2],
        Migration {
            version: 4,
            name: "004_v2",
            sql: "CREATE TABLE v2_test (id INTEGER PRIMARY KEY);",
        },
    ];
    let outcome = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        &migrations,
        600,
    )
    .unwrap()
    .expect("pending upgrade handled");
    assert_eq!(outcome.result, BootUpgradeResult::Migrated);
    let pending_state = read_state(&root).unwrap().expect("startup must still complete the upgrade");
    assert_eq!(pending_state.phase, UpgradePhase::Migrating);
    assert!(pending_state.rollback_snapshot.is_some());
    complete_boot(&root, "0.4.0", 650).unwrap();
    assert!(read_state(&root).unwrap().is_none());
    let s = Store::open_readonly(&root.db_path()).unwrap();
    let n: i64 = s
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='v2_test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        s.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
    let kinds: Vec<String> = Store::open_readonly(&root.db_path())
        .unwrap()
        .prepare("SELECT kind FROM events ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(
        kinds.contains(&"upgrade.completed".to_string()),
        "{kinds:?}"
    );
}

#[test]
fn failed_migration_restores_pre_upgrade_data_and_keeps_old_schema() {
    let (_t, root) = fixture("up-fail");
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 3).unwrap();
    let migrations: Vec<Migration> = vec![
        MIGRATIONS[0],
        MIGRATIONS[1],
        MIGRATIONS[2],
        Migration {
            version: 4,
            name: "004_good",
            sql: "CREATE TABLE v2_test (id INTEGER PRIMARY KEY);",
        },
        Migration {
            version: 5,
            name: "005_bad",
            sql: "CREATE TABLE broken (",
        },
    ];
    let err = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        &migrations,
        600,
    )
    .unwrap_err();
    assert!(
        matches!(err, UpgradeError::MigrationFailed { .. }),
        "{err:?}"
    );
    let s = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(
        s.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    let n: i64 = s
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='v2_test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0);
    let events: Vec<String> = s
        .prepare("SELECT kind FROM events")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(events, vec!["before.upgrade".to_string()]);
    let st = read_state(&root)
        .unwrap()
        .expect("rolled back state kept for diagnostics");
    assert_eq!(st.phase, UpgradePhase::RolledBack);
    assert!(
        st.error.as_deref().unwrap_or("").contains("005_bad"),
        "{:?}",
        st.error
    );
}

#[test]
fn rollback_command_restores_backup_and_is_idempotent_safe() {
    let (_t, root) = fixture("up-rollback");
    let st = prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 3).unwrap();
    // Simulate partial external change after preparation.
    {
        let mut s = Store::open(&root.db_path(), 3).unwrap();
        s.write_tx(Actor::runtime(), 550, |_| {
            Ok((
                (),
                vec![NewEvent::new(
                    "after.prepare",
                    serde_json::json!({}),
                )],
            ))
        })
        .unwrap();
    }
    let report = rollback_upgrade(&root).unwrap();
    assert!(report.activated);
    let s = Store::open_readonly(&root.db_path()).unwrap();
    let events: Vec<String> = s
        .prepare("SELECT kind FROM events ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        events,
        vec![
            "before.upgrade".to_string(),
            "restore.activated".to_string()
        ]
    );
    let st2 = read_state(&root).unwrap().unwrap();
    assert_eq!(st2.phase, UpgradePhase::RolledBack);
    assert_eq!(st2.pre_upgrade_backup_id, st.pre_upgrade_backup_id);
}


#[test]
fn startup_failure_after_migration_restores_pre_upgrade_snapshot() {
    let (_t, root) = fixture("up-start-fail");
    prepare_upgrade(&root, "0.4.0", true, 500, "0.3.0", 3).unwrap();
    let migrations: Vec<Migration> = vec![
        MIGRATIONS[0],
        MIGRATIONS[1],
        MIGRATIONS[2],
        Migration {
            version: 4,
            name: "004_v2",
            sql: "CREATE TABLE v2_test (id INTEGER PRIMARY KEY);",
        },
    ];
    let outcome = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        &migrations,
        600,
    )
    .unwrap()
    .expect("pending upgrade handled");
    assert_eq!(outcome.result, BootUpgradeResult::Migrated);
    let pending = read_state(&root).unwrap().unwrap();
    assert_eq!(pending.phase, UpgradePhase::Migrating);
    assert!(pending.rollback_snapshot.is_some());
    // The new Runtime never called complete_boot (simulated startup crash).
    let recovered = run_pending_boot(
        &root,
        "0.4.0",
        PROTOCOL_VERSION,
        &[PROTOCOL_VERSION],
        &migrations,
        700,
    )
    .unwrap()
    .expect("incomplete migration recovered");
    assert_eq!(recovered.result, BootUpgradeResult::RecoveredStartupFailure);
    let state = read_state(&root).unwrap().unwrap();
    assert_eq!(state.phase, UpgradePhase::RolledBack);
    assert!(state.error.as_deref().unwrap_or("").contains("startup"));
    assert!(state.rollback_snapshot.is_none());
    let s = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(
        s.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    let v2: i64 = s
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='v2_test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(v2, 0);
    let kinds: Vec<String> = s
        .prepare("SELECT kind FROM events ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(kinds.contains(&"before.upgrade".to_string()), "{kinds:?}");
    assert!(
        kinds.contains(&"upgrade.startup_failed_rolled_back".to_string()),
        "{kinds:?}"
    );
}

#[test]
fn runtime_restart_invalidates_previous_epoch_leases_and_redispatches() {
    use common::TestRoot;
    use serde_json::json;
    use tango_swarm::client::Client;
    use tango_swarm::config::SwarmConfig;
    use tango_swarm::lifecycle::{RunningServer, ServerOptions};

    let t = TestRoot::new("up-lease-epoch");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "epoch fencing", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "w", "capabilities": ["code"]}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "epoch task", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let before = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let old_lease = before["task"]["leaseId"].as_str().unwrap().to_string();
    let old_token = before["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();

    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let stale = c
        .request(
            "lease.renew",
            json!({"leaseId": old_lease, "fencingToken": old_token, "ttlMs": 30_000}),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);
    let after = c.request("task.get", json!({"taskId": task_id})).unwrap();
    assert_eq!(after["task"]["status"], "assigned", "{after}");
    assert_ne!(after["task"]["leaseId"].as_str().unwrap(), old_lease);
    let new_token = after["leases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|lease| lease["fencingToken"].as_i64().unwrap())
        .max()
        .unwrap();
    assert!(new_token > old_token);
    let scoped = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let scoped_kinds: Vec<&str> = scoped["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert!(scoped_kinds.contains(&"lease.invalidated_on_restart"), "{scoped_kinds:?}");
    let all_events = c
        .request("audit.query", json!({"limit": 500}))
        .unwrap();
    let all_kinds: Vec<&str> = all_events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert!(all_kinds.contains(&"runtime.epoch_changed"), "{all_kinds:?}");
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn upgrade_drain_pauses_active_work_records_checkpoint_and_exits_75() {
    use common::TestRoot;
    use serde_json::json;
    use std::time::Duration;
    use tango_swarm::client::Client;
    use tango_swarm::config::SwarmConfig;
    use tango_swarm::lifecycle::{RunningServer, ServerOptions};

    let t = TestRoot::new("up-drain");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "drain upgrade", "autonomy": "guarded", "budgetCny": 10}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "w", "capabilities": ["code"]}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "active work", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let started = c
        .request(
            "runtime.prepareUpgrade",
            json!({"targetVersion": "0.4.0", "graceMs": 250}),
        )
        .unwrap();
    assert_eq!(started["accepted"], true);
    assert_eq!(started["phase"], "draining");
    assert_eq!(started["pausedSwarmIds"], json!([swarm_id]));
    // Drain waits for cooperative/timed-out convergence before preparing backup.
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, EXIT_UPGRADE_RESTART);
    let state = read_state(&root).unwrap().expect("upgrade state prepared");
    assert_eq!(state.phase, UpgradePhase::Prepared);
    assert_eq!(state.target_runtime_version, "0.4.0");
    let db = Store::open_readonly(&root.db_path()).unwrap();
    let kinds: Vec<String> = db
        .prepare("SELECT kind FROM events ORDER BY seq")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(kinds.contains(&"upgrade.drain_started".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"upgrade.checkpoint_recorded".to_string()), "{kinds:?}");
    assert!(kinds.iter().any(|k| k == "swarm.pause_requested"), "{kinds:?}");
    let task_status: String = db
        .query_row("SELECT status FROM tasks WHERE id=?1", [&task_id], |r| r.get(0))
        .unwrap();
    assert_eq!(task_status, "paused");
    let _ = Duration::from_millis(1);
}

#[cfg(unix)]
#[test]
fn idle_runtime_auto_adopts_newer_binary_version() {
    use common::TestRoot;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use tango_swarm::config::SwarmConfig;
    use tango_swarm::lifecycle::{RunningServer, ServerOptions};

    let t = TestRoot::new("up-auto-adopt");
    let fake = t.path.join("tango-new");
    std::fs::write(&fake, "#!/bin/sh\necho 'tango 9.9.9'\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = SwarmRoot::at(t.path.join("runtime"));
    let mut config = SwarmConfig {
        upgrade_auto_adopt: true,
        upgrade_binary: Some(fake),
        upgrade_check_seconds: 1,
        ..SwarmConfig::default()
    };
    config.upgrade_check_seconds = 1;
    let mut opts = ServerOptions::new(root.clone(), config);
    opts.upgrade_check_interval = Some(Duration::from_millis(50));
    let srv = RunningServer::start(opts).unwrap();
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, EXIT_UPGRADE_RESTART);
    let state = read_state(&root).unwrap().expect("idle adoption prepared upgrade");
    assert_eq!(state.phase, UpgradePhase::Prepared);
    assert_eq!(state.target_runtime_version, "9.9.9");
}
