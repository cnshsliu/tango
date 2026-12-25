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
    let owner = ObjectOwner {
        kind: "test".into(),
        id: "o1".into(),
    };
    let d = objects
        .publish_and_register(
            &mut store,
            b"artifact-one",
            owner.clone(),
            "content",
            Actor::runtime(),
            10,
        )
        .unwrap();
    store
        .write_tx(Actor::runtime(), 20, |_| {
            Ok((
                (),
                vec![tango_swarm::events::NewEvent::new(
                    "test.ev",
                    serde_json::json!({"x":1}),
                )],
            ))
        })
        .unwrap();
    let sum = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    assert_eq!(sum.state, BackupState::Complete);
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.backups_dir().join(&sum.id).join("manifest.json")).unwrap(),
    )
    .unwrap();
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
    let snap =
        Store::open_readonly(&root.backups_dir().join(&sum.id).join("database.sqlite")).unwrap();
    let n: i64 = snap
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
}

#[test]
fn backup_runs_during_concurrent_writes() {
    let (_t, root, mut store, _objects) = fixture("bk-concurrent");
    let writer_root = root.clone();
    let backup_thread =
        std::thread::spawn(move || create_backup(&writer_root, BackupKind::Auto, 5000, "0.3.0", 1));
    for n in 0..60 {
        let n = n as i64;
        store
            .write_tx(Actor::runtime(), 1000 + n, |_| {
                Ok((
                    (),
                    vec![tango_swarm::events::NewEvent::new(
                        "write",
                        serde_json::json!({"n": n}),
                    )],
                ))
            })
            .unwrap();
    }
    let sum = backup_thread.join().unwrap().unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(report.ok, "{:?}", report.errors);
    // The snapshot must contain every committed event prefix it claims to represent.
    let snap =
        Store::open_readonly(&root.backups_dir().join(&sum.id).join("database.sqlite")).unwrap();
    let n: i64 = snap
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert!((0..=60).contains(&n));
}

#[test]
fn verify_detects_missing_or_tampered_database_and_object() {
    let (_t, root, mut store, objects) = fixture("bk-corrupt");
    let owner = ObjectOwner {
        kind: "test".into(),
        id: "o".into(),
    };
    let d = objects
        .publish_and_register(
            &mut store,
            b"payload",
            owner,
            "content",
            Actor::runtime(),
            10,
        )
        .unwrap();
    let sum = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    let obj_path = root
        .backups_dir()
        .join("objects/sha256")
        .join(&d[..2])
        .join(&d);
    std::fs::write(&obj_path, b"broken").unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(!report.ok);
    assert!(
        report.errors.iter().any(|e| e.contains(&d)),
        "{:?}",
        report.errors
    );
    let db_path = root.backups_dir().join(&sum.id).join("database.sqlite");
    std::fs::write(&db_path, b"not sqlite").unwrap();
    let report = verify_backup(&root, &sum.id).unwrap();
    assert!(!report.ok);
    assert!(!report.database_ok);
}

#[test]
fn prune_keeps_newest_n_never_last_and_gcs_shared_objects() {
    let (_t, root, mut store, objects) = fixture("bk-prune");
    let owner = ObjectOwner {
        kind: "test".into(),
        id: "o".into(),
    };
    let old_digest = objects
        .publish_and_register(
            &mut store,
            b"old",
            owner.clone(),
            "content",
            Actor::runtime(),
            10,
        )
        .unwrap();
    let b1 = create_backup(&root, BackupKind::Manual, 1000, "0.3.0", 1).unwrap();
    // Release the old object from the live database before the second backup so
    // only b1 references it in the backup CAS.
    store
        .connection()
        .execute("DELETE FROM object_refs WHERE digest=?1", [&old_digest])
        .unwrap();
    store
        .connection()
        .execute("DELETE FROM objects WHERE digest=?1", [&old_digest])
        .unwrap();
    let new_digest = objects
        .publish_and_register(
            &mut store,
            b"new",
            owner,
            "content",
            Actor::runtime(),
            20,
        )
        .unwrap();
    let b2 = create_backup(&root, BackupKind::Manual, 2000, "0.3.0", 1).unwrap();
    let b3 = create_backup(&root, BackupKind::BeforeUpgrade, 3000, "0.3.0", 1).unwrap();
    let report = prune_backups(&root, 2, 4000).unwrap();
    assert_eq!(report.deleted_backups, vec![b1.id.clone()]);
    assert_eq!(report.kept.len(), 2);
    assert!(list_backups(&root).unwrap().iter().all(|b| b.id != b1.id));
    let old_obj = root
        .backups_dir()
        .join("objects/sha256")
        .join(&old_digest[..2])
        .join(&old_digest);
    let new_obj = root
        .backups_dir()
        .join("objects/sha256")
        .join(&new_digest[..2])
        .join(&new_digest);
    assert!(
        !old_obj.exists(),
        "old unreferenced backup object should be removed"
    );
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
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let res = c
        .request("backup.create", serde_json::json!({"kind":"manual"}))
        .unwrap();
    let id = res["backupId"].as_str().unwrap().to_string();
    assert!(res["objectCount"].as_u64().is_some());
    let list = c.request("backup.list", serde_json::json!({})).unwrap();
    assert_eq!(list["backups"][0]["id"], id);
    let ver = c
        .request("backup.verify", serde_json::json!({"backupId": id}))
        .unwrap();
    assert_eq!(ver["ok"], true);
    let mut events = c.subscribe(Some(0), None).unwrap();
    let mut kinds = Vec::new();
    for _ in 0..2 {
        match events.next(Duration::from_secs(2)).unwrap() {
            tango_swarm::client::StreamItem::Event(e) => kinds.push(e.kind),
            other => panic!("{other:?}"),
        }
    }
    assert!(
        kinds.contains(&"backup.started".to_string()),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&"backup.completed".to_string()),
        "{kinds:?}"
    );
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
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    assert!(
        wait_until(
            || list_backups(&root)
                .map(|l| !l.is_empty())
                .unwrap_or(false),
            Duration::from_secs(5)
        ),
        "automatic backup did not run"
    );
    // Make the shared backup object directory impossible to create.
    let shared = root.backups_dir().join("objects");
    let moved = root.backups_dir().join("objects-hold");
    std::fs::rename(&shared, &moved).unwrap();
    std::fs::write(&shared, b"not a directory").unwrap();
    assert!(
        wait_until(
            || {
                let head = c
                    .request("runtime.status", serde_json::json!({}))
                    .unwrap()["lastEventSeq"]
                    .as_u64()
                    .unwrap_or(0);
                let mut sub = c.subscribe(Some(head.saturating_sub(10)), None).unwrap();
                let deadline = std::time::Instant::now() + Duration::from_millis(400);
                while std::time::Instant::now() < deadline {
                    match sub.next(Duration::from_millis(100)) {
                        Ok(tango_swarm::client::StreamItem::Event(e))
                            if e.kind == "backup.failed" =>
                        {
                            return true
                        }
                        _ => {}
                    }
                }
                false
            },
            Duration::from_secs(5)
        ),
        "backup.failed was not emitted"
    );
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}
