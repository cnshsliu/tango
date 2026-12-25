mod common;
use common::TestRoot;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::store::migrations::Migration;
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
    let tables: Vec<String> = s
        .connection()
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    for name in [
        "events",
        "object_refs",
        "objects",
        "runtime_meta",
        "schema_migrations",
        "supervised_processes",
    ] {
        assert!(tables.iter().any(|x| x == name), "missing {name}");
    }
    assert_eq!(s.schema_version().unwrap(), 1);
    s.migrate().unwrap(); // idempotent
    assert_eq!(s.schema_version().unwrap(), 1);
    assert!(!s.meta_get("runtime_id").unwrap().unwrap().is_empty());
    assert!(!s.meta_get("created_at_ms").unwrap().unwrap().is_empty());
    assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("1"));
}

#[test]
fn events_are_append_only_and_seq_increases() {
    let t = TestRoot::new("events");
    let mut s = open(&t);
    s.migrate().unwrap();
    let a = Actor::runtime();
    s.write_tx(a.clone(), 1000, |_tx| {
        Ok((
            (),
            vec![NewEvent::new("test.one", serde_json::json!({"n":1}))],
        ))
    })
    .unwrap();
    s.write_tx(a, 2000, |_tx| {
        Ok((
            (),
            vec![NewEvent::new("test.two", serde_json::json!({"n":2}))],
        ))
    })
    .unwrap();
    let seqs = s.event_seqs().unwrap();
    assert_eq!(seqs.len(), 2);
    assert!(seqs[1] > seqs[0]);
    let err = s
        .connection()
        .execute("UPDATE events SET kind='x' WHERE seq=?1", [seqs[0]]);
    assert!(err.is_err());
    let err = s
        .connection()
        .execute("DELETE FROM events WHERE seq=?1", [seqs[0]]);
    assert!(err.is_err());
}

#[test]
fn failed_business_transaction_leaves_no_event_and_sequence_usable() {
    let t = TestRoot::new("rollback");
    let mut s = open(&t);
    s.migrate().unwrap();
    let a = Actor::runtime();
    let res: Result<(), StoreError> = s.write_tx(a.clone(), 1001, |tx| {
        tx.execute("INSERT INTO runtime_meta(key,value) VALUES('bad','2')", [])
            .unwrap();
        Err(StoreError::Invalid("boom".into()))
    });
    assert!(res.is_err());
    assert!(s.meta_get("bad").unwrap().is_none());
    assert_eq!(s.event_seqs().unwrap().len(), 0);
    s.write_tx(a, 1002, |_| {
        Ok(((), vec![NewEvent::new("test.good", serde_json::json!({}))]))
    })
    .unwrap();
    assert_eq!(s.event_seqs().unwrap().len(), 1);
}

#[test]
fn migration_checksum_tamper_and_newer_schema_are_refused() {
    let t = TestRoot::new("mig");
    let mut s = open(&t);
    s.migrate().unwrap();
    s.connection()
        .execute(
            "UPDATE schema_migrations SET checksum='deadbeef' WHERE version=1",
            [],
        )
        .unwrap();
    drop(s);
    let mut s2 = open(&t);
    assert!(matches!(
        s2.migrate(),
        Err(StoreError::MigrationChecksum { .. })
    ));
    let t2 = TestRoot::new("future");
    let mut raw = open(&t2);
    raw.migrate().unwrap();
    raw.connection()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    drop(raw);
    let mut future = open(&t2);
    assert!(matches!(
        future.migrate(),
        Err(StoreError::SchemaTooNew { found: 99, .. })
    ));
}

#[test]
fn quick_check_detects_garbage_database() {
    let t = TestRoot::new("corrupt");
    std::fs::create_dir_all(t.path.join("db")).unwrap();
    std::fs::write(
        t.path.join("db/swarm.db"),
        b"not a sqlite database at all....................",
    )
    .unwrap();
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    assert!(Store::open(&root.db_path(), 1).is_err());
}

#[test]
fn events_round_trip_with_actor_payload_and_filters() {
    let t = TestRoot::new("events-query");
    let mut s = open(&t);
    s.migrate().unwrap();
    let mut ev = NewEvent::new("task.created", serde_json::json!({"title":"x"}));
    ev.swarm_id = Some("swarm-1".into());
    ev.task_id = Some("task-1".into());
    s.write_tx(Actor::runtime(), 1234, |_| Ok(((), vec![ev])))
        .unwrap();
    s.write_tx(Actor::runtime(), 1235, |_| {
        Ok(((), vec![NewEvent::new("task.done", serde_json::json!({}))]))
    })
    .unwrap();
    let all = s.events_after(0, None, 10).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].kind, "task.created");
    assert_eq!(all[0].occurred_at_ms, 1234);
    assert_eq!(all[0].payload, serde_json::json!({"title":"x"}));
    assert_eq!(s.last_event_seq().unwrap(), all[1].seq);
    let only = s
        .events_after(0, Some(&["task.done".to_string()]), 10)
        .unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].kind, "task.done");
    assert!(s.events_after(all[1].seq, None, 10).unwrap().is_empty());
}

#[test]
fn pragmas_and_readonly_connection_behave() {
    let t = TestRoot::new("pragmas");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    std::fs::create_dir_all(root.db_dir()).unwrap();
    let mut s = Store::open(&root.db_path(), 1).unwrap();
    s.migrate().unwrap();
    let q = |sql: &str| -> i64 { s.connection().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        s.connection()
            .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap()
            .to_lowercase(),
        "wal"
    );
    assert_eq!(q("PRAGMA foreign_keys"), 1);
    assert_eq!(q("PRAGMA trusted_schema"), 0);
    assert_eq!(q("PRAGMA synchronous"), 2);
    assert_eq!(q("PRAGMA wal_autocheckpoint"), 1000);
    assert_eq!(q("PRAGMA busy_timeout"), 5000);

    let ro = Store::open_readonly(&root.db_path()).unwrap();
    let version: i64 = ro
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);
    assert!(ro
        .execute("INSERT INTO runtime_meta(key,value) VALUES('x','y')", [])
        .is_err());
    let fk: i64 = ro
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
}

#[test]
fn failed_migration_rolls_back_and_keeps_previous_schema() {
    let t = TestRoot::new("mig-rollback");
    let mut s = open(&t);
    s.migrate().unwrap();
    let bad = Migration {
        version: 2,
        name: "002_bad",
        sql: "CREATE TABLE extra (id INTEGER); CREATE TABLE broken (;",
    };
    let migrations = [tango_swarm::store::migrations::MIGRATIONS[0], bad];
    let err = s.migrate_with(&migrations).unwrap_err();
    assert!(matches!(
        err,
        StoreError::MigrationFailed { version: 2, .. }
    ));
    assert_eq!(s.schema_version().unwrap(), 1);
    let rows: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    let extra: i64 = s
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='extra'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(extra, 0);
}
