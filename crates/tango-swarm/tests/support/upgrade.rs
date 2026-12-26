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
