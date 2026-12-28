mod common;
use common::TestRoot;
use tango_swarm::events::Actor;
use tango_swarm::objects::{ObjectIssue, ObjectOwner, ObjectStore};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::{Store, StoreError};

fn setup(tag: &str) -> (TestRoot, SwarmRoot, Store, ObjectStore) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    store.migrate().unwrap();
    let objects = ObjectStore::new(&root);
    (t, root, store, objects)
}

fn owner(kind: &str, id: &str) -> ObjectOwner {
    ObjectOwner {
        kind: kind.into(),
        id: id.into(),
    }
}

#[test]
fn report_publication_binds_fenced_bytes_to_the_deliverable() {
    use serde_json::json;
    use tango_swarm::client::Client;
    use tango_swarm::config::SwarmConfig;
    use tango_swarm::lifecycle::{RunningServer, ServerOptions};
    let t = TestRoot::new("report-publication");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let sid = c
        .request("swarm.create", json!({"goal":"compare quotes"}))
        .unwrap()["swarmId"]
        .clone();
    c.request(
        "member.add",
        json!({"swarmId":sid,"role":"analyst","name":"A","capabilities":["analysis"]}),
    )
    .unwrap();
    let task = c.request("task.create", json!({"swarmId":sid,"title":"report","risk":"medium","requiredCapabilities":["analysis"]})).unwrap()["taskId"].clone();
    let detail = c.request("task.get", json!({"taskId":task})).unwrap();
    let lease = &detail["leases"][0];
    let report = "Vendor A: ¥18 incl. tax; source: quote A, 2026-12-01.";
    let digest = tango_swarm::objects::sha256_hex(report.as_bytes());
    let args = json!({"taskId":task,"kind":"report","summary":"comparison","reportText":report,
        "leaseId":detail["task"]["leaseId"],"fencingToken":lease["fencingToken"]});
    for (key, val) in [
        ("reportText", json!(" \n")),
        ("reportText", json!("x".repeat(262145))),
        ("digest", json!("0".repeat(64))),
        ("fencingToken", json!(null)),
        ("fencingToken", json!(-1)),
    ] {
        let mut bad = args.clone();
        bad[key] = val;
        assert!(
            c.request("deliverable.add", bad).is_err(),
            "accepted invalid {key}"
        );
    }
    let mut unbacked = args.clone();
    unbacked.as_object_mut().unwrap().remove("reportText");
    unbacked["digest"] = json!(digest);
    unbacked["refUri"] = json!(format!("cas:sha256:{digest}"));
    assert!(c.request("deliverable.add", unbacked).is_err());
    let objects = ObjectStore::new(&root);
    assert!(!objects.path_for(&digest).exists());
    let added = c.request("deliverable.add", args.clone()).unwrap();
    assert_eq!(added["digest"], digest);
    assert_eq!(objects.read_verified(&digest).unwrap(), report.as_bytes());
    let db = rusqlite::Connection::open(root.db_path()).unwrap();
    let refs: i64 = db.query_row("SELECT COUNT(*) FROM object_refs WHERE owner_kind='deliverable' AND owner_id=?1 AND digest=?2", [added["deliverableId"].as_str().unwrap(), &digest], |r| r.get(0)).unwrap();
    assert_eq!(refs, 1);
    std::fs::write(objects.path_for(&digest), b"changed").unwrap();
    assert!(c.request("task.complete", args).is_err());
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
    let owner = owner("test", "owner-1");
    let digest = objects
        .publish_and_register(
            &mut store,
            b"artifact",
            owner.clone(),
            "content",
            Actor::runtime(),
            5000,
        )
        .unwrap();
    assert_eq!(objects.read_verified(&digest).unwrap(), b"artifact");
    let n: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM object_refs WHERE digest=?1 AND owner_kind='test' AND owner_id='owner-1'",
            [&digest],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(store.event_seqs().unwrap().len(), 1);
    let ev = &store.events_after(0, None, 10).unwrap()[0];
    assert_eq!(ev.kind, "object.put");
    assert_eq!(ev.payload["digest"], digest);
    assert_eq!(ev.payload["size"], 8);
    assert_eq!(ev.payload["ownerKind"], "test");
    assert_eq!(ev.payload["ownerId"], "owner-1");
    assert_eq!(ev.payload["role"], "content");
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
fn put_bytes_refuses_corrupt_existing_object_without_overwriting() {
    let (_t, _root, _store, objects) = setup("obj-put-corrupt");
    let (d, _) = objects.put_bytes(b"good bytes").unwrap();
    std::fs::write(objects.path_for(&d), b"tampered").unwrap();
    let err = objects.put_bytes(b"good bytes").unwrap_err().to_string();
    assert!(err.contains(&d), "{err}");
    assert_eq!(std::fs::read(objects.path_for(&d)).unwrap(), b"tampered");
}

#[test]
fn gc_respects_refs_and_safety_window_and_scans_issues() {
    let (_t, _root, mut store, objects) = setup("obj-gc");
    let owner = owner("test", "o");
    let referenced = objects
        .publish_and_register(
            &mut store,
            b"keep",
            owner.clone(),
            "content",
            Actor::runtime(),
            10,
        )
        .unwrap();
    let unreferenced = objects
        .publish_and_register(
            &mut store,
            b"drop",
            owner.clone(),
            "content",
            Actor::runtime(),
            10,
        )
        .unwrap();
    store
        .connection()
        .execute("DELETE FROM object_refs WHERE digest=?1", [&unreferenced])
        .unwrap();
    let report = objects.gc(&mut store, 20, 100).unwrap();
    assert_eq!(report.deleted_objects, 0, "inside safety window");
    let report = objects.gc(&mut store, 200, 100).unwrap();
    assert_eq!(report.deleted_objects, 1);
    assert!(objects.path_for(&referenced).exists());
    assert!(!objects.path_for(&unreferenced).exists());
    assert_eq!(report.scanned_issues, 0);

    let missing_digest = objects
        .publish_and_register(
            &mut store,
            b"will vanish",
            owner,
            "content",
            Actor::runtime(),
            300,
        )
        .unwrap();
    std::fs::remove_file(objects.path_for(&missing_digest)).unwrap();
    let issues = objects.scan(&store).unwrap();
    assert!(issues
        .iter()
        .any(|i| matches!(i, ObjectIssue::MissingFile { digest, .. } if digest == &missing_digest)));
}

#[test]
fn tmp_files_older_than_window_are_cleaned() {
    let (_t, _root, mut store, objects) = setup("obj-tmp");
    let tmp = objects.tmp_dir().join("stale.tmp");
    std::fs::write(&tmp, b"partial").unwrap();
    let report = objects.gc(&mut store, 9_999_999_999_999, 100).unwrap();
    assert!(report.deleted_tmp >= 1);
    assert!(!tmp.exists());
    assert_eq!(report.scanned_issues, 0);
}

#[test]
fn invalid_digests_are_rejected_without_path_traversal() {
    let (_t, root, mut store, objects) = setup("obj-digest");
    for bad in [
        "../../../../etc/passwd".to_string(),
        "A".repeat(64),
        format!("{}../", "a".repeat(61)),
        "a".repeat(63),
    ] {
        assert!(objects.read_verified(&bad).is_err(), "{bad}");
        let p = objects.path_for(&bad);
        assert!(p.starts_with(root.path()), "{p:?}");
        let res = ObjectStore::add_ref(&mut store, &owner("t", "i"), "content", &bad, 1);
        assert!(matches!(res, Err(StoreError::Invalid(_))));
    }
}

#[test]
fn add_ref_requires_registered_object_and_then_inserts() {
    let (_t, _root, mut store, objects) = setup("obj-add-ref");
    let (digest, _) = objects.put_bytes(b"bytes").unwrap();
    let o = owner("test", "ref-owner");
    assert!(ObjectStore::add_ref(&mut store, &o, "content", &digest, 5).is_err());
    objects
        .publish_and_register(
            &mut store,
            b"bytes",
            owner("test", "first"),
            "content",
            Actor::runtime(),
            5,
        )
        .unwrap();
    ObjectStore::add_ref(&mut store, &o, "content", &digest, 6).unwrap();
    let n: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM object_refs WHERE digest=?1 AND owner_kind='test' AND owner_id='ref-owner' AND role='content'",
            [&digest],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn scan_reports_size_mismatch_digest_mismatch_and_orphans_but_not_tmp() {
    let (_t, _root, mut store, objects) = setup("obj-scan");
    let data_owner = owner("test", "scan");
    let sized = objects
        .publish_and_register(
            &mut store,
            b"size-a",
            data_owner.clone(),
            "s",
            Actor::runtime(),
            1,
        )
        .unwrap();
    std::fs::write(objects.path_for(&sized), b"size-a-longer").unwrap();
    let tampered = objects
        .publish_and_register(
            &mut store,
            b"twelve bytes",
            data_owner,
            "d",
            Actor::runtime(),
            1,
        )
        .unwrap();
    std::fs::write(objects.path_for(&tampered), b"TWELVE BYTES").unwrap();

    // Orphan file under the CAS tree is reported; tmp files are not.
    let orphan = objects
        .path_for(&"f".repeat(64))
        .parent()
        .unwrap()
        .join(format!("{}.orphan", "f".repeat(64)));
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, b"orphan").unwrap();
    let tmp = objects.tmp_dir().join("not-an-orphan.tmp");
    std::fs::write(&tmp, b"partial").unwrap();

    let issues = objects.scan(&store).unwrap();
    assert!(issues.iter().any(|i| matches!(
        i,
        ObjectIssue::SizeMismatch { digest, db_size: 6, disk_size: 13 }
            if digest == &sized
    )), "{issues:?}");
    assert!(issues.iter().any(|i| matches!(
        i,
        ObjectIssue::DigestMismatch { digest } if digest == &tampered
    )), "{issues:?}");
    assert!(issues
        .iter()
        .any(|i| matches!(i, ObjectIssue::OrphanFile { path } if path == &orphan)));
    assert!(!issues.iter().any(|i| matches!(
        i,
        ObjectIssue::OrphanFile { path } if path == &tmp
    )));
}

#[test]
fn copy_verified_to_writes_atomic_dest_cas() {
    let (_t, root, _store, objects) = setup("obj-copy");
    let (d, _) = objects.put_bytes(b"copy me").unwrap();
    let dest_root = root.path().join("backup-objects");
    let n = objects.copy_verified_to(&d, &dest_root).unwrap();
    assert_eq!(n, 7);
    let dest_path = dest_root.join("sha256").join(&d[..2]).join(&d);
    assert_eq!(std::fs::read(&dest_path).unwrap(), b"copy me");
    assert_eq!(objects.copy_verified_to(&d, &dest_root).unwrap(), 7);

    std::fs::write(objects.path_for(&d), b"corrupt").unwrap();
    assert!(objects.copy_verified_to(&d, &dest_root).is_err());
}

#[cfg(unix)]
#[test]
fn object_files_and_dirs_are_private_on_unix() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, _root, _store, objects) = setup("obj-perms");
    let (d, _) = objects.put_bytes(b"secret").unwrap();
    let path = objects.path_for(&d);
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);
    let dir_mode = std::fs::metadata(path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
}
