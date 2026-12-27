mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn lease_for(c: &Client, task_id: &str) -> (String, i64) {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == lease_id.as_str())
        .unwrap();
    (lease_id, lease["fencingToken"].as_i64().unwrap())
}

fn complete_deliverable(c: &Client, task_id: &str, summary: &str) {
    let (lease_id, token) = lease_for(c, task_id);
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "patch",
            "summary": summary,
            "evidence": {"tests": "pass"},
        }),
    )
    .unwrap();
    c.request(
        "task.complete",
        json!({ "leaseId": lease_id, "fencingToken": token }),
    )
    .unwrap();
}

fn wait_retro(c: &Client, swarm_id: &str) -> Value {
    assert!(
        wait_until(
            || c.request("retro.list", json!({}))
                .map(|v| v["retrospectives"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["swarmId"] == swarm_id))
                .unwrap_or(false),
            Duration::from_secs(10),
        ),
        "retrospective for {swarm_id} was not generated"
    );
    c.request("retro.get", json!({ "retrospectiveId": swarm_id }))
        .unwrap()["retrospective"]
        .clone()
}

fn complete_team_run(c: &Client, team_id: &str, project: &str, goal: &str) -> String {
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "autonomy": "guarded",
                "budgetCny": 30,
                "projectRoot": project,
                "acceptance": [{"id": "run-ok", "text": "run delivered with evidence"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = c
        .request(
            "team.apply",
            json!({ "swarmId": swarm_id, "teamId": team_id }),
        )
        .unwrap();
    assert_eq!(applied["freshAuthorizationRequired"], true);

    // Each implementer has a distinct capability so model observations are deterministic.
    let task_a = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "alpha work",
                "requiredCapabilities": ["code-a"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_b = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "beta work",
                "requiredCapabilities": ["code-b"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_a_detail = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    assert_eq!(task_a_detail["task"]["assigneeMemberId"].is_string(), true);
    let (lease_b, token_b) = lease_for(c, &task_b);
    // First attempt fails, then the retry stays on the only member capable of code-b.
    let failed = c
        .request(
            "task.fail",
            json!({
                "leaseId": lease_b,
                "fencingToken": token_b,
                "reason": "first attempt failed tests",
            }),
        )
        .unwrap();
    assert_eq!(failed["status"], "rework");
    let retried = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert_eq!(retried["task"]["attempt"], 2);
    complete_deliverable(c, &task_b, "beta patch");
    complete_deliverable(c, &task_a, "alpha patch");
    // A private message payload must never appear in the retrospective.
    c.request(
        "message.send",
        json!({
            "swarmId": swarm_id,
            "intent": "notification",
            "groupName": "team",
            "payload": {"note": "PRIVATE_MESSAGE_PAYLOAD_DO_NOT_EXPORT"},
        }),
    )
    .unwrap();
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "run-ok",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {"verified": true},
        }),
    )
    .unwrap();
    swarm_id
}

#[test]
fn retrospectives_feed_pinned_versioned_profiles_with_safe_rollback_and_isolation() {
    let t = TestRoot::new("team-learning");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let project_a = t.path.join("project-a");
    let project_b = t.path.join("project-b");
    let project_a_str = project_a.to_string_lossy().to_string();
    let project_b_str = project_b.to_string_lossy().to_string();
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();

    // Build a reusable team from a completed source run with model hints per role.
    let source_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "seed long-term team",
                "autonomy": "guarded",
                "budgetCny": 10,
                "projectRoot": project_a_str,
                "acceptance": [{"id": "seed", "text": "source completed"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    for (role, name, caps, model) in [
        ("implementer", "alpha", json!(["code", "code-a"]), "model-a"),
        ("implementer", "beta", json!(["code", "code-b"]), "model-b"),
        ("reviewer", "reviewer", json!(["review"]), "review-model"),
    ] {
        c.request(
            "member.add",
            json!({
                "swarmId": source_id,
                "role": role,
                "name": name,
                "capabilities": caps,
                "model": model,
            }),
        )
        .unwrap();
    }
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": source_id,
            "criterionId": "seed",
            "status": "satisfied",
            "evaluatedBy": "user",
        }),
    )
    .unwrap();
    let source_retro = wait_retro(&c, &source_id);
    // A success without task/deliverable evidence is marked uncertain, never a causal claim.
    assert_eq!(source_retro["evidenceSufficiency"], "insufficient");
    assert_eq!(source_retro["uncertain"], true);
    assert_eq!(source_retro["confidence"], "low");
    assert_eq!(source_retro["canInferCausality"], false);
    assert_eq!(source_retro["contributionRanking"], Value::Null);
    assert!(source_retro["recommendations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["kind"] == "evidence_capture"));
    assert!(!source_retro.to_string().contains(&project_a_str));

    let promoted = c
        .request(
            "team.promote",
            json!({ "swarmId": source_id, "name": "Learning Crew" }),
        )
        .unwrap();
    let team_id = promoted["teamId"].as_str().unwrap().to_string();
    assert_eq!(promoted["team"]["profile"]["currentVersion"], 1);
    assert_eq!(promoted["team"]["profile"]["pinnedVersion"], Value::Null);
    assert_eq!(promoted["team"]["profile"]["autoOptimize"], true);
    assert!(promoted["team"]["projectScopeHash"].is_string());
    assert!(!promoted["team"].to_string().contains(&project_a_str));
    assert!(!promoted["team"].to_string().contains("allowedDirs"));
    assert!(!promoted["team"].to_string().contains("budgetCny"));

    // Project isolation: a team learned in project A cannot be applied to project B.
    let foreign = c
        .request(
            "swarm.create",
            json!({
                "goal": "foreign project",
                "autonomy": "guarded",
                "budgetCny": 5,
                "projectRoot": project_b_str,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked = c
        .request(
            "team.apply",
            json!({ "swarmId": foreign, "teamId": team_id }),
        )
        .unwrap_err();
    assert_eq!(blocked.code, ErrorCode::Conflict);

    // Run 1: a single successful run is not enough to optimize the profile.
    let run1 = complete_team_run(&c, &team_id, &project_a_str, "run one");
    let retro1 = wait_retro(&c, &run1);
    assert_eq!(retro1["teamId"], team_id);
    assert_eq!(retro1["metrics"]["tasksCompleted"], 2);
    assert_eq!(retro1["metrics"]["averageAttempts"], 1.5);
    assert_eq!(retro1["metrics"]["firstPassRate"], 0.5);
    assert_eq!(retro1["metrics"]["causalClaim"], "none");
    assert_eq!(retro1["confidence"], "medium");
    assert_eq!(retro1["evidenceSufficiency"], "sufficient");
    assert!(!retro1.to_string().contains(&project_a_str));
    assert!(!retro1
        .to_string()
        .contains("PRIVATE_MESSAGE_PAYLOAD_DO_NOT_EXPORT"));
    let model_stats = retro1["modelStats"].as_array().unwrap();
    let model_a = model_stats
        .iter()
        .find(|s| s["role"] == "implementer" && s["model"] == "model-a")
        .unwrap();
    let model_b = model_stats
        .iter()
        .find(|s| s["role"] == "implementer" && s["model"] == "model-b")
        .unwrap();
    assert_eq!(model_a["attempts"], 1);
    assert_eq!(model_a["firstAttemptCompletions"], 1);
    assert_eq!(model_b["attempts"], 2);
    assert_eq!(model_b["firstAttemptCompletions"], 0);
    let profile = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(profile["effectiveVersion"], 1);
    assert_eq!(profile["profile"]["currentVersion"], 1);
    assert_eq!(
        profile["profile"]["evaluations"].as_array().unwrap().len(),
        1
    );

    // Pin v1 so automatic optimization may only suggest, never apply.
    c.request(
        "team.profile.pin",
        json!({ "teamId": team_id, "version": 1, "reason": "freeze stable team" }),
    )
    .unwrap();
    let pinned = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(pinned["profile"]["pinnedVersion"], 1);

    // Run 2 supplies repeated evidence; while pinned this produces a pending suggestion.
    let run2 = complete_team_run(&c, &team_id, &project_a_str, "run two");
    wait_retro(&c, &run2);
    assert!(wait_until(
        || c.request("team.profile", json!({ "teamId": team_id }))
            .map(|v| v["profile"]["pendingSuggestion"].is_object())
            .unwrap_or(false),
        Duration::from_secs(10),
    ));
    let pinned_profile = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(pinned_profile["profile"]["currentVersion"], 1);
    assert_eq!(pinned_profile["profile"]["pinnedVersion"], 1);
    assert_eq!(
        pinned_profile["profile"]["versions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let suggestion = &pinned_profile["profile"]["pendingSuggestion"];
    assert_eq!(
        suggestion["proposedConfig"]["modelPreferences"]["implementer"],
        "model-a"
    );
    assert_eq!(
        suggestion["proposedConfig"]["verification"]["requireIndependentReview"],
        true
    );
    let proposed_roles = suggestion["proposedConfig"]["roles"].as_array().unwrap();
    let impl_roles: Vec<&Value> = proposed_roles
        .iter()
        .filter(|r| r["role"] == "implementer")
        .collect();
    assert_eq!(impl_roles.len(), 2);
    for role in &impl_roles {
        assert_eq!(role["model"], "model-a");
        let caps = role["capabilities"].as_array().unwrap();
        assert!(caps
            .iter()
            .all(|c| ["code", "code-a", "code-b"].contains(&c.as_str().unwrap())));
    }
    assert!(suggestion["basis"]["retrospectiveIds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == run1.as_str()));
    assert!(
        suggestion["basis"]["metrics"]["modelStats"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );

    // Pinned profiles refuse direct suggestion application.
    let refused = c
        .request("team.profile.applySuggestion", json!({ "teamId": team_id }))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);

    // Unpin and explicitly apply the pending suggestion => immutable version 2.
    let unpinned = c
        .request(
            "team.profile.unpin",
            json!({ "teamId": team_id, "applyPending": true }),
        )
        .unwrap();
    assert_eq!(unpinned["appliedVersion"], 2);
    let v2_profile = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(v2_profile["effectiveVersion"], 2);
    assert_eq!(v2_profile["profile"]["currentVersion"], 2);
    assert_eq!(v2_profile["profile"]["pinnedVersion"], Value::Null);
    assert_eq!(v2_profile["profile"]["pendingSuggestion"], Value::Null);
    assert_eq!(
        v2_profile["profile"]["versions"].as_array().unwrap().len(),
        2
    );
    let v1 = &v2_profile["profile"]["versions"][0]["config"];
    let v2 = &v2_profile["profile"]["versions"][1]["config"];
    // Version 1 remains immutable baseline (model-b preserved on beta).
    assert!(v1["roles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["model"] == "model-b"));
    assert!(v2["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["role"] == "implementer")
        .all(|r| r["model"] == "model-a"));
    assert_eq!(v2["verification"]["requireIndependentReview"], true);
    assert_eq!(v1["verification"]["requireIndependentReview"], true);
    let diff = c
        .request(
            "team.profile.diff",
            json!({ "teamId": team_id, "fromVersion": 1, "toVersion": 2 }),
        )
        .unwrap();
    let changes = diff["changes"].as_array().unwrap();
    assert!(changes
        .iter()
        .any(|ch| ch["path"] == "modelPreferences.implementer" && ch["to"] == "model-a"));
    assert!(changes.iter().any(|ch| ch["path"] == "roles"));
    assert!(diff["to"]["metrics"]["observedRuns"].as_i64().unwrap() >= 2);

    // A future run applies the new version's model hints.
    let next = c
        .request(
            "swarm.create",
            json!({
                "goal": "versioned run",
                "autonomy": "guarded",
                "budgetCny": 5,
                "projectRoot": project_a_str,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = c
        .request("team.apply", json!({ "swarmId": next, "teamId": team_id }))
        .unwrap();
    assert_eq!(applied["teamProfileVersion"], 2);
    let added = applied["addedMembers"].as_array().unwrap();
    let impl_models: Vec<&str> = added
        .iter()
        .filter(|m| m["role"] == "implementer")
        .map(|m| m["model"].as_str().unwrap())
        .collect();
    assert_eq!(impl_models, vec!["model-a", "model-a"]);

    // Manual rollback creates immutable version 3 equal to v1 and unpins/clears pending.
    let rolled = c
        .request(
            "team.profile.rollback",
            json!({ "teamId": team_id, "toVersion": 1, "reason": "experiment regressed" }),
        )
        .unwrap();
    assert_eq!(rolled["version"], 3);
    let v3_profile = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(v3_profile["profile"]["currentVersion"], 3);
    assert_eq!(
        v3_profile["profile"]["versions"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        v3_profile["profile"]["versions"][2]["config"],
        v2_profile["profile"]["versions"][0]["config"]
    );
    assert_eq!(
        v3_profile["profile"]["versions"][0]["config"],
        v2_profile["profile"]["versions"][0]["config"]
    );
    let rollback_diff = c
        .request(
            "team.profile.diff",
            json!({ "teamId": team_id, "fromVersion": 2, "toVersion": 3 }),
        )
        .unwrap();
    assert!(rollback_diff["changes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|ch| ch["path"] == "modelPreferences.implementer"
            && ch["from"] == "model-a"
            && ch["kind"] == "removed"));

    // Pausing automatic optimization is persisted; manual RPC remains available.
    let disabled = c
        .request(
            "team.profile.auto",
            json!({ "teamId": team_id, "enabled": false, "reason": "freeze experiments" }),
        )
        .unwrap();
    assert_eq!(disabled["autoOptimize"], false);
    let final_profile = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(final_profile["profile"]["autoOptimize"], false);

    // The whole flow is auditable through returned events.
    let audit = c
        .request("audit.query", json!({ "swarmId": team_id, "limit": 500 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "team.promoted",
        "profile.pinned",
        "profile.suggestion_pending",
        "profile.unpinned",
        "profile.version_created",
        "profile.rolled_back",
        "profile.auto_optimize_changed",
    ] {
        assert!(
            kinds.iter().any(|k| k == expected),
            "missing event {expected}"
        );
    }
    let exported = c
        .request("retro.export", json!({ "retrospectiveId": run2 }))
        .unwrap();
    assert_eq!(exported["metadataOnly"], true);
    assert_eq!(exported["retrospective"]["canInferCausality"], false);
}
