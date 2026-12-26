mod common;
use common::TestRoot;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::store::migrations::{Migration, MIGRATIONS, SCHEMA_VERSION_LATEST};
use tango_swarm::store::{Store, StoreError};

fn open(t: &TestRoot) -> Store {
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    std::fs::create_dir_all(root.db_dir()).unwrap();
    Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).unwrap()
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
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION_LATEST);
    s.migrate().unwrap(); // idempotent
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION_LATEST);
    assert!(!s.meta_get("runtime_id").unwrap().unwrap().is_empty());
    assert!(!s.meta_get("created_at_ms").unwrap().unwrap().is_empty());
    assert_eq!(
        s.meta_get("schema_version").unwrap().as_deref(),
        Some(SCHEMA_VERSION_LATEST.to_string().as_str())
    );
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
    assert!(Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).is_err());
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
fn events_after_kind_filters_prefix_exact_empty_and_limits() {
    let t = TestRoot::new("events-filters");
    let mut s = open(&t);
    s.migrate().unwrap();
    let mut append = |kind: &str, at_ms: i64| {
        s.write_tx(Actor::runtime(), at_ms, |_| {
            Ok(((), vec![NewEvent::new(kind, serde_json::json!({}))]))
        })
        .unwrap();
    };
    append("task.created", 1000);
    append("object.put", 1001);
    append("task.updated", 1002);
    append("test.one", 1003);
    append("task.created", 1004);

    let kinds_of = |evs: &[tango_swarm::events::EventRecord]| -> Vec<String> {
        evs.iter().map(|e| e.kind.clone()).collect()
    };

    let all = s.events_after(0, None, 10).unwrap();
    assert_eq!(
        kinds_of(&all),
        [
            "task.created",
            "object.put",
            "task.updated",
            "test.one",
            "task.created"
        ]
    );
    assert!(all.windows(2).all(|w| w[0].seq < w[1].seq));

    // Prefix filter matches task.* only, never object.put.
    let task = s.events_after(0, Some(&["task.".to_string()]), 10).unwrap();
    assert_eq!(
        kinds_of(&task),
        ["task.created", "task.updated", "task.created"]
    );
    assert!(task
        .iter()
        .all(|e| e.kind.starts_with("task.") && e.kind != "object.put"));

    // Exact filter matches only the exact kind.
    let exact = s
        .events_after(0, Some(&["test.one".to_string()]), 10)
        .unwrap();
    assert_eq!(kinds_of(&exact), ["test.one"]);
    let exact_task = s
        .events_after(0, Some(&["task.created".to_string()]), 10)
        .unwrap();
    assert_eq!(kinds_of(&exact_task), ["task.created", "task.created"]);

    // Several filters OR together.
    let mixed = s
        .events_after(
            0,
            Some(&["test.one".to_string(), "object.".to_string()]),
            10,
        )
        .unwrap();
    assert_eq!(kinds_of(&mixed), ["object.put", "test.one"]);

    // Some(&[]) is no filter, same as None.
    let empty_filter = s.events_after(0, Some(&[]), 10).unwrap();
    assert_eq!(kinds_of(&empty_filter), kinds_of(&all));

    // seq > boundary excludes the boundary row itself.
    let after_second = s.events_after(all[1].seq, None, 10).unwrap();
    assert_eq!(
        kinds_of(&after_second),
        ["task.updated", "test.one", "task.created"]
    );
    assert!(after_second.iter().all(|e| e.seq > all[1].seq));
    let after_second_task = s
        .events_after(all[1].seq, Some(&["task.".to_string()]), 10)
        .unwrap();
    assert_eq!(
        kinds_of(&after_second_task),
        ["task.updated", "task.created"]
    );
    assert!(s.events_after(all[4].seq, None, 10).unwrap().is_empty());

    // limit is honored, with and without filters.
    let limit2 = s.events_after(0, None, 2).unwrap();
    assert_eq!(kinds_of(&limit2), ["task.created", "object.put"]);
    let limit2_task = s.events_after(0, Some(&["task.".to_string()]), 2).unwrap();
    assert_eq!(kinds_of(&limit2_task), ["task.created", "task.updated"]);
    let after_with_limit = s
        .events_after(all[0].seq, Some(&["task.".to_string()]), 1)
        .unwrap();
    assert_eq!(kinds_of(&after_with_limit), ["task.updated"]);
    assert!(s.events_after(0, None, 0).unwrap().is_empty());
}

#[test]
fn pragmas_and_readonly_connection_behave() {
    let t = TestRoot::new("pragmas");
    let root = tango_swarm::paths::SwarmRoot::at(&t.path);
    std::fs::create_dir_all(root.db_dir()).unwrap();
    let mut s = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).unwrap();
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
    assert_eq!(version, SCHEMA_VERSION_LATEST);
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
    let bad_version = SCHEMA_VERSION_LATEST + 1;
    let bad = Migration {
        version: bad_version,
        name: "bad_migration",
        sql: "CREATE TABLE extra (id INTEGER); CREATE TABLE broken (;",
    };
    let mut migrations: Vec<Migration> = MIGRATIONS.to_vec();
    migrations.push(bad);
    let err = s.migrate_with(&migrations).unwrap_err();
    assert!(matches!(
        err,
        StoreError::MigrationFailed { version, .. } if version == bad_version
    ));
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION_LATEST);
    let rows: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, MIGRATIONS.len() as i64);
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
