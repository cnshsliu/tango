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
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    store.migrate().unwrap();
    store
        .write_tx(Actor::runtime(), 100, |_| {
            Ok((
                (),
                vec![NewEvent::new("kept.ev", serde_json::json!({}))],
            ))
        })
        .unwrap();
    (t, root)
}

#[test]
fn shadow_restore_is_verified_and_leaves_live_untouched() {
    let (_t, root) = seed("restore-shadow");
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    store
        .write_tx(Actor::runtime(), 300, |_| {
            Ok((
                (),
                vec![NewEvent::new("later.ev", serde_json::json!({}))],
            ))
        })
        .unwrap();
    drop(store);
    let report = prepare_shadow(&root, &b.id, None).unwrap();
    assert!(report.ok, "{:?}", report.errors);
    let report_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(report.path.join("restore-report.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report_json["ok"], true);
    let shadow_db = Store::open_readonly(&report.path.join("db/swarm.db")).unwrap();
    assert_eq!(
        shadow_db
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    let live = Store::open_readonly(&root.db_path()).unwrap();
    assert_eq!(
        live.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn activate_replaces_live_and_new_runtime_reads_backup_state() {
    let (_t, root) = seed("restore-activate");
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    store
        .write_tx(Actor::runtime(), 300, |_| {
            Ok((
                (),
                vec![NewEvent::new("later.ev", serde_json::json!({}))],
            ))
        })
        .unwrap();
    drop(store);
    let shadow = prepare_shadow(&root, &b.id, None).unwrap();
    let activated = activate_shadow(&root, &shadow.shadow_id).unwrap();
    assert!(activated.activated);
    assert!(std::path::Path::new(&activated.replaced_dir).exists());

    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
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
    assert_eq!(
        kinds,
        vec!["kept.ev".to_string(), "restore.activated".to_string()]
    );
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn activation_refuses_when_runtime_running() {
    let t = TestRoot::new("restore-running");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let bid = c
        .request("backup.create", serde_json::json!({}))
        .unwrap()["backupId"]
        .as_str()
        .unwrap()
        .to_string();
    let shadow = prepare_shadow(&root, &bid, None).unwrap();
    assert!(matches!(
        activate_shadow(&root, &shadow.shadow_id).unwrap_err(),
        RestoreError::RuntimeRunning
    ));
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
    let mut m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    m["schemaVersion"] = serde_json::json!(99);
    std::fs::write(&manifest_path, serde_json::to_vec(&m).unwrap()).unwrap();
    let report = prepare_shadow(&root, &b.id, None).unwrap();
    assert!(!report.ok);
    assert!(
        report.errors.iter().any(|e| e.contains("schema")),
        "{:?}",
        report.errors
    );
}

#[test]
fn activation_fault_rolls_back_to_identical_live_files() {
    let (_t, root) = seed("restore-fault");
    let b = create_backup(&root, BackupKind::Manual, 200, "0.3.0", 1).unwrap();
    let shadow = prepare_shadow(&root, &b.id, None).unwrap();
    let before = std::fs::read(root.db_path()).unwrap();
    let err = activate_shadow_with_fault(&root, &shadow.shadow_id, ActivateFault::AfterMovingLiveDb)
        .unwrap_err();
    assert!(matches!(err, RestoreError::InjectedFault));
    assert_eq!(std::fs::read(root.db_path()).unwrap(), before);
}
