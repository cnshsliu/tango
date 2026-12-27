mod common;
use common::{wait_until, TestRoot};
use serde_json::json;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn completed_swarm_archives_automatically_and_teams_reuse_without_permissions() {
    let t = TestRoot::new("archive-teams");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    c.request(
        "secret.register",
        json!({
            "name": "archive-secret",
            "source": "environment",
            "variable": "ARCHIVE_TEST_SECRET",
            "allowedHosts": ["example.com"],
        }),
    )
    .unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "archived delivery",
                "autonomy": "autonomous",
                "budgetCny": 50,
                "acceptance": [{"id": "c1", "text": "delivery complete", "required": true}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let _member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "impl",
                "capabilities": ["code"],
                "allowedDirs": ["/tmp/secret-grant"],
                "allowedTools": ["shell"],
                "budgetCny": 25,
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "deliver artifact",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["leases"][0]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "command",
            "refUri": "git:abc123",
            "summary": "artifact delivered",
            "evidence": {"test": "pass"},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {"verified": true},
        }),
    )
    .unwrap();

    // Completion triggers automatic durable archiving without an explicit request.
    assert!(
        wait_until(
            || {
                c.request("archive.list", json!({}))
                    .map(|v| v["archives"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|a| a["archiveId"] == swarm_id.as_str()))
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "completed swarm was not auto-archived"
    );
    assert!(root.path().join("archives").join(format!("{swarm_id}.json")).is_file());
    let archive = c
        .request("archive.get", json!({ "archiveId": swarm_id }))
        .unwrap();
    assert_eq!(archive["archive"]["schemaVersion"], 1);
    assert_eq!(archive["archive"]["swarm"]["goal"], "archived delivery");
    assert_eq!(archive["archive"]["tasks"][0]["status"], "completed");
    assert_eq!(
        archive["archive"]["deliverables"][0]["summary"],
        "artifact delivered"
    );
    assert_eq!(
        archive["archive"]["acceptanceStates"][0]["status"],
        "satisfied"
    );
    let archive_text = archive.to_string();
    for forbidden in [
        "allowedDirs",
        "allowedTools",
        "budgetCny",
        "secret_refs",
        "secret-grant",
        "ARCHIVE_TEST_SECRET",
    ] {
        assert!(
            !archive_text.contains(forbidden),
            "archive leaked {forbidden}: {archive_text}"
        );
    }
    let exported = c
        .request("archive.export", json!({ "archiveId": swarm_id }))
        .unwrap();
    assert_eq!(exported["archive"]["archiveId"], swarm_id);
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "swarm.archived"));

    // Promote the archived team and verify logical roles/experience are kept without grants.
    let promoted = c
        .request(
            "team.promote",
            json!({ "swarmId": swarm_id, "name": "Delivery Crew" }),
        )
        .unwrap();
    let team_id = promoted["teamId"].as_str().unwrap().to_string();
    let team = &promoted["team"];
    assert_eq!(team["name"], "Delivery Crew");
    assert_eq!(team["sourceSwarmId"], swarm_id);
    let roles = team["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0]["role"], "implementer");
    assert_eq!(roles[0]["capabilities"], json!(["code"]));
    assert_eq!(
        team["experience"]["deliverables"][0]["summary"],
        "artifact delivered"
    );
    let team_text = team.to_string();
    for forbidden in [
        "allowedDirs",
        "allowedTools",
        "budgetCny",
        "secret",
        "/tmp/secret-grant",
    ] {
        assert!(!team_text.contains(forbidden), "team leaked {forbidden}: {team_text}");
    }
    let teams = c.request("team.list", json!({})).unwrap();
    assert_eq!(teams["teams"][0]["teamId"], team_id);
    assert_eq!(teams["teams"][0]["roleCount"], 1);
    let loaded = c.request("team.get", json!({ "teamId": team_id })).unwrap();
    assert_eq!(loaded["team"]["name"], "Delivery Crew");

    // Reusing a profile cannot introduce capabilities outside a delegation.
    let parent = c.request("swarm.create", json!({"goal":"parent", "budgetCny":20, "autoTeam":false})).unwrap()["swarmId"].clone();
    c.request("member.add", json!({"swarmId":parent,"role":"analyst","name":"analyst","capabilities":["analysis","code"]})).unwrap();
    for cap in ["analysis", "code"] {
        let child = c.request("swarm.create", json!({"goal":"delegated", "parentSwarmId":parent,
            "allowedCapabilities":[cap], "budgetCny":5, "autoTeam":false})).unwrap()["swarmId"].clone();
        let result = c.request("team.apply", json!({"swarmId":child,"teamId":team_id}));
        if cap == "analysis" {
            assert_eq!(result.unwrap_err().code, tango_swarm::protocol::ErrorCode::Conflict);
            let detail = c.request("swarm.get", json!({"swarmId":child})).unwrap();
            assert_eq!(detail["members"], json!([]));
            assert!(detail["swarm"]["teamId"].is_null());
        } else {
            assert_eq!(result.unwrap()["addedMembers"].as_array().unwrap().len(), 1);
        }
    }

    // Applying the team to a new Swarm creates fresh members with empty grants and zero budget.
    let next_swarm = c
        .request(
            "swarm.create",
            json!({ "goal": "next delivery", "autonomy": "guarded", "budgetCny": 20 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = c
        .request(
            "team.apply",
            json!({ "swarmId": next_swarm, "teamId": team_id }),
        )
        .unwrap();
    assert_eq!(applied["freshAuthorizationRequired"], true);
    assert_eq!(applied["addedMembers"].as_array().unwrap().len(), 1);
    let next_detail = c.request("swarm.get", json!({ "swarmId": next_swarm })).unwrap();
    let reused_member = &next_detail["members"][0];
    assert_eq!(reused_member["role"], "implementer");
    assert_eq!(reused_member["allowedDirs"], json!([]));
    assert_eq!(reused_member["allowedTools"], json!([]));
    assert_eq!(reused_member["budgetCny"], 0.0);
    assert_eq!(reused_member["capabilities"], json!(["code"]));
    let reapplied = c
        .request(
            "team.apply",
            json!({ "swarmId": next_swarm, "teamId": team_id }),
        )
        .unwrap();
    assert_eq!(reapplied["addedMembers"].as_array().unwrap().len(), 0);
    assert_eq!(reapplied["skippedRoles"].as_array().unwrap().len(), 1);
    let next_audit = c
        .request("audit.query", json!({ "swarmId": next_swarm, "limit": 100 }))
        .unwrap();
    assert!(next_audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "team.applied"));

    // Archive pruning requires explicit target/age, respects swarm state, and records evidence.
    let explicit_prune = c
        .request(
            "archive.prune",
            json!({ "archiveId": swarm_id }),
        )
        .unwrap();
    assert_eq!(explicit_prune["count"], 1);
    assert!(c
        .request("archive.get", json!({ "archiveId": swarm_id }))
        .is_err());
    let missing_prune = c
        .request("archive.prune", json!({ "archiveId": swarm_id }))
        .unwrap_err();
    assert_eq!(missing_prune.code, tango_swarm::protocol::ErrorCode::NotFound);
    let no_criteria = c.request("archive.prune", json!({})).unwrap_err();
    assert_eq!(no_criteria.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    // Non-completed Swarms cannot be promoted.
    let not_done = c
        .request("team.promote", json!({ "swarmId": next_swarm }))
        .unwrap_err();
    assert_eq!(not_done.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Team deletion removes the profile; applying it afterwards fails clearly.
    let deleted = c
        .request("team.delete", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    let gone = c
        .request("team.get", json!({ "teamId": team_id }))
        .unwrap_err();
    assert_eq!(gone.code, tango_swarm::protocol::ErrorCode::NotFound);
    let apply_gone = c
        .request(
            "team.apply",
            json!({ "swarmId": next_swarm, "teamId": team_id }),
        )
        .unwrap_err();
    assert_eq!(apply_gone.code, tango_swarm::protocol::ErrorCode::NotFound);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn archive_prune_and_team_delete_release_refs_without_deleting_referenced_objects() {
    use tango_swarm::events::Actor;
    use tango_swarm::objects::{ObjectOwner, ObjectStore};
    use tango_swarm::store::migrations::SCHEMA_VERSION_LATEST;
    use tango_swarm::store::Store;

    let t = TestRoot::new("archive-gc-refs");
    let root = SwarmRoot::at(t.path.join("runtime"));
    root.ensure_dirs().unwrap();
    let mut seed_store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).unwrap();
    seed_store.migrate().unwrap();
    let objects = ObjectStore::new(&root);
    let digest = objects
        .publish_and_register(
            &mut seed_store,
            b"referenced artifact",
            ObjectOwner {
                kind: "test".into(),
                id: "seed".into(),
            },
            "content",
            Actor::runtime(),
            1,
        )
        .unwrap();
    // A separate truly unreferenced object row + file that GC should reclaim.
    let (orphan_digest, _) = objects.put_bytes(b"orphan artifact").unwrap();
    seed_store
        .write_tx(Actor::runtime(), 2, |tx| {
            tx.execute(
                "INSERT OR REPLACE INTO objects(digest,size,created_at_ms) VALUES(?1,?2,?3)",
                rusqlite::params![orphan_digest, 14i64, 2i64],
            )?;
            Ok(((), Vec::new()))
        })
        .unwrap();
    drop(seed_store);

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "artifact archive refs",
                "autonomy": "guarded",
                "budgetCny": 10,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "member.add",
        json!({"swarmId": swarm_id, "role": "implementer", "name": "m", "capabilities": ["code"]}),
    )
    .unwrap();
    let task_id = c
        .request(
            "task.create",
            json!({"swarmId": swarm_id, "title": "artifact", "requiredCapabilities": ["code"]}),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let detail = c.request("task.get", json!({"taskId": task_id})).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "report",
            "digest": digest,
            "summary": "large report",
            "evidence": {"verified": true},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({"leaseId": lease_id, "fencingToken": token}),
    )
    .unwrap();
    c.request(
        "acceptance.evaluate",
        json!({"swarmId": swarm_id, "criterionId": "a1", "status": "satisfied", "evaluatedBy": "user"}),
    )
    .unwrap();
    assert!(wait_until(
        || c.request("archive.get", json!({"archiveId": swarm_id}))
            .map(|v| v["archive"]["integrity"]["degraded"] == false)
            .unwrap_or(false),
        Duration::from_secs(8)
    ));
    let ref_kinds = |digest: &str| -> Vec<String> {
        let db = Store::open_readonly(&root.db_path()).unwrap();
        let mut stmt = db
            .prepare("SELECT owner_kind FROM object_refs WHERE digest=?1 ORDER BY owner_kind")
            .unwrap();
        let rows = stmt
            .query_map([digest], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows
    };
    let archived_refs = ref_kinds(&digest);
    assert!(archived_refs.contains(&"archive".to_string()), "{archived_refs:?}");
    assert!(archived_refs.contains(&"deliverable".to_string()), "{archived_refs:?}");

    let team = c
        .request("team.promote", json!({"swarmId": swarm_id}))
        .unwrap();
    let team_id = team["teamId"].as_str().unwrap().to_string();
    assert!(ref_kinds(&digest).contains(&"team".to_string()));
    let deleted = c
        .request("team.delete", json!({"teamId": team_id}))
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    assert!(!ref_kinds(&digest).contains(&"team".to_string()));
    assert!(objects.path_for(&digest).is_file(), "team.delete must not delete archive-referenced object");
    assert!(
        !objects.path_for(&orphan_digest).is_file(),
        "unreferenced object should be reclaimed after team.delete GC"
    );

    let pruned = c
        .request("archive.prune", json!({"archiveId": swarm_id}))
        .unwrap();
    assert_eq!(pruned["count"], 1);
    let remaining = ref_kinds(&digest);
    assert!(!remaining.contains(&"archive".to_string()), "{remaining:?}");
    assert!(remaining.contains(&"deliverable".to_string()), "{remaining:?}");
    assert!(objects.path_for(&digest).is_file(), "deliverable-referenced object must survive prune");
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}
