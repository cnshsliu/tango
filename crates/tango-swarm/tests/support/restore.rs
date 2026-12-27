mod common;
use common::TestRoot;
use std::time::Duration;
use tango_swarm::backup::{
    backup_object_path, create_backup, verify_backup, BackupKind,
};
use tango_swarm::objects::{ObjectOwner, ObjectStore};
use tango_swarm::client::{Client, StreamItem};
use tango_swarm::config::SwarmConfig;
use tango_swarm::events::{Actor, NewEvent};
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::restore::*;
use tango_swarm::store::Store;
use serde_json::json;
use std::path::Path;
use std::process::Command;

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


fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=test", "-c", "user.email=test@local"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn dir_contains_bytes(dir: &Path, needle: &[u8]) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    return true;
                }
            }
        }
    }
    false
}

#[test]
fn shadow_restore_detects_missing_git_commit_and_keeps_live_untouched() {
    let t = TestRoot::new("restore-git-commit");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.txt"), "v1\n").unwrap();
    git(&repo, &["add", "app.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);

    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "git backup",
                "autonomy": "guarded",
                "budgetCny": 5,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let backup = c
        .request("backup.create", json!({"kind": "manual"}))
        .unwrap()["backupId"]
        .as_str()
        .unwrap()
        .to_string();
    let manifest_path = root.backups_dir().join(&backup).join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let refs = manifest["gitRefs"].as_array().unwrap();
    assert!(
        refs.iter().any(|entry| {
            entry["repo"] == repo.display().to_string()
                && entry["commit"] == commit
                && entry["name"] == "main"
        }),
        "backup manifest must capture Git refs/commits: {manifest}"
    );
    assert!(verify_backup(&root, &backup).unwrap().ok);

    // Simulate a lost commit: the manifest still names a commit object that no
    // longer exists in the repository.
    manifest["gitRefs"][0]["commit"] = json!("0000000000000000000000000000000000000000");
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let report = verify_backup(&root, &backup).unwrap();
    assert!(!report.ok, "missing Git commit must fail verification");
    assert!(
        report.errors.iter().any(|error| error.contains("git commit")),
        "{:?}",
        report.errors
    );
    let shadow = prepare_shadow(&root, &backup, None).unwrap();
    assert!(!shadow.ok, "shadow restore must fail on missing Git commit");
    assert!(
        shadow.errors.iter().any(|error| error.contains("git commit")),
        "{:?}",
        shadow.errors
    );
    // Live runtime and its data remain untouched.
    let status = c.request("runtime.status", json!({})).unwrap();
    assert_eq!(status["state"], "running");
    let swarm = c.request("swarm.get", json!({"swarmId": swarm_id})).unwrap();
    assert_eq!(swarm["swarm"]["goal"], "git backup");
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn shadow_restore_rejects_corrupt_backup_object_and_keeps_live_untouched() {
    let (_t, root) = seed("restore-corrupt-object");
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    let objects = ObjectStore::new(&root);
    let digest = objects
        .publish_and_register(
            &mut store,
            b"artifact-before-corruption",
            ObjectOwner {
                kind: "test".into(),
                id: "owner".into(),
            },
            "content",
            Actor::runtime(),
            50,
        )
        .unwrap();
    drop(store);
    let backup = create_backup(&root, BackupKind::Manual, 100, "0.3.0", 1).unwrap();
    assert!(verify_backup(&root, &backup.id).unwrap().ok);
    let object_path = backup_object_path(&root, &digest);
    std::fs::write(&object_path, b"corrupted-object").unwrap();

    let report = verify_backup(&root, &backup.id).unwrap();
    assert!(!report.ok);
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains(&digest)),
        "{:?}",
        report.errors
    );
    let shadow = prepare_shadow(&root, &backup.id, None).unwrap();
    assert!(!shadow.ok, "shadow restore must reject corrupted backup objects");
    assert!(
        shadow.errors.iter().any(|error| error.contains(&digest)),
        "{:?}",
        shadow.errors
    );
    let live = Store::open_readonly(&root.db_path()).unwrap();
    let live_objects: i64 = live
        .query_row("SELECT COUNT(*) FROM objects", [], |row| row.get(0))
        .unwrap();
    assert_eq!(live_objects, 1, "live runtime data must remain untouched");
}

#[test]
fn backup_contains_no_secret_values_and_shadow_keeps_broker_reference() {
    let marker = "sk-restore-secret-marker-4d7e21";
    std::env::set_var("TANGO_TEST_RESTORE_SECRET", marker);
    let t = TestRoot::new("restore-secret-ref");
    let root = SwarmRoot::at(t.path.join("runtime"));
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "secret backup", "autonomy": "guarded", "budgetCny": 5}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "secret.register",
        json!({
            "name": "provider-key",
            "source": "environment",
            "variable": "TANGO_TEST_RESTORE_SECRET",
            "swarmId": swarm_id,
        }),
    )
    .unwrap();
    let backup = c
        .request("backup.create", json!({"kind": "manual"}))
        .unwrap()["backupId"]
        .as_str()
        .unwrap()
        .to_string();
    let backup_dir = root.backups_dir().join(&backup);
    assert!(
        !dir_contains_bytes(&backup_dir, marker.as_bytes()),
        "backup must not contain raw secret values"
    );
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();

    let shadow = prepare_shadow(&root, &backup, None).unwrap();
    assert!(shadow.ok, "{:?}", shadow.errors);
    let activated = activate_shadow(&root, &shadow.shadow_id).unwrap();
    assert!(activated.activated);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let listed = c.request("secret.list", json!({"swarmId": swarm_id})).unwrap();
    assert_eq!(listed["secrets"][0]["name"], "provider-key");
    assert_eq!(listed["secrets"][0]["available"], true);
    assert!(listed.to_string().find(marker).is_none());
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
    std::env::remove_var("TANGO_TEST_RESTORE_SECRET");
}
