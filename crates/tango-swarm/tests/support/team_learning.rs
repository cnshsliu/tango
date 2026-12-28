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

fn read_team_doc(t: &TestRoot, team_id: &str) -> Value {
    let path = t.path.join("teams").join(format!("{team_id}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn write_team_doc(t: &TestRoot, team_id: &str, team: &Value) {
    let path = t.path.join("teams").join(format!("{team_id}.json"));
    std::fs::write(&path, serde_json::to_vec_pretty(team).unwrap()).unwrap();
}

fn audit_kinds(c: &Client, scope_id: &str) -> Vec<String> {
    c.request("audit.query", json!({ "swarmId": scope_id, "limit": 500 }))
        .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

/// Seeds a completed source run and promotes it into a long-term team whose two implementer
/// members own disjoint deterministic capability shapes (`shape-a`/`shape-c` -> model-a,
/// `shape-b` -> model-b).
fn promote_learning_team(c: &Client, t: &TestRoot, project: &str) -> (String, String, Value) {
    let source_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "seed learning team",
                "autonomy": "guarded",
                "budgetCny": 10,
                "projectRoot": project,
                "acceptance": [{"id": "seed-ok", "text": "source completed"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    for (role, name, caps, model) in [
        (
            "implementer",
            "alpha",
            json!(["code", "shape-a", "shape-c"]),
            "model-a",
        ),
        ("implementer", "beta", json!(["code", "shape-b"]), "model-b"),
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
            "criterionId": "seed-ok",
            "status": "satisfied",
            "evaluatedBy": "user",
        }),
    )
    .unwrap();
    wait_retro(c, &source_id);
    let promoted = c
        .request(
            "team.promote",
            json!({ "swarmId": source_id, "name": "Comparable Crew" }),
        )
        .unwrap();
    let team_id = promoted["teamId"].as_str().unwrap().to_string();
    let v1_config = c
        .request("team.profile", json!({ "teamId": team_id }))
        .unwrap()["effectiveConfig"]
        .clone();
    let _ = t;
    (source_id, team_id, v1_config)
}

/// Runs a team-linked swarm with a deterministic task mix. Each entry of `tasks` is one task's
/// required capabilities; `shape-b` tasks fail once before completing (model-b performs worse),
/// everything else completes on the first attempt. Acceptance is satisfied unless
/// `evaluate_acceptance` is false.
fn run_linked_team_tasks(
    c: &Client,
    team_id: &str,
    project: &str,
    goal: &str,
    tasks: &[&[&str]],
    criterion_id: &str,
) -> String {
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "autonomy": "guarded",
                "budgetCny": 30,
                "projectRoot": project,
                "acceptance": [{"id": criterion_id, "text": "run delivered with evidence"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request("team.apply", json!({ "swarmId": swarm_id, "teamId": team_id }))
        .unwrap();
    for (idx, caps) in tasks.iter().enumerate() {
        let task_id = c
            .request(
                "task.create",
                json!({
                    "swarmId": swarm_id,
                    "title": format!("task {idx}"),
                    "requiredCapabilities": caps.to_vec(),
                }),
            )
            .unwrap()["taskId"]
            .as_str()
            .unwrap()
            .to_string();
        if caps.contains(&"shape-b") {
            let (lease_id, token) = lease_for(c, &task_id);
            c.request(
                "task.fail",
                json!({
                    "leaseId": lease_id,
                    "fencingToken": token,
                    "reason": "first attempt failed tests",
                }),
            )
            .unwrap();
        }
        complete_deliverable(c, &task_id, "deterministic patch");
    }
    if !tasks.is_empty() {
        c.request(
            "acceptance.evaluate",
            json!({
                "swarmId": swarm_id,
                "criterionId": criterion_id,
                "status": "satisfied",
                "evaluatedBy": "user",
                "evidence": {"verified": true},
            }),
        )
        .unwrap();
    }
    swarm_id
}

fn profile_of(c: &Client, team_id: &str) -> Value {
    c.request("team.profile", json!({ "teamId": team_id })).unwrap()
}

fn wait_pending_suggestion(c: &Client, team_id: &str) -> Value {
    assert!(
        wait_until(
            || profile_of(c, team_id)
                .get("profile")
                .map(|p| p["pendingSuggestion"].is_object())
                .unwrap_or(false),
            Duration::from_secs(10),
        ),
        "pending profile suggestion never appeared"
    );
    profile_of(c, team_id)["profile"]["pendingSuggestion"].clone()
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
    // The version carries comparable-run evidence, not just a count of all team runs.
    assert_eq!(
        v2_profile["profile"]["versions"][1]["basis"]["comparability"]["comparableRuns"],
        2
    );
    assert!(v2_profile["profile"]["versions"][1]["basis"]["comparability"]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["role"] == "implementer" && r["comparable"] == true));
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

/// Runs whose task capability shapes differ must never be pooled into a model ranking; a
/// `limited`-evidence run must not complete the reproduction requirement either.
#[test]
fn optimization_requires_comparable_task_shapes_across_runs() {
    let t = TestRoot::new("team-learning-shapes");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let project = t.path.join("project-a");
    let project_str = project.to_string_lossy().to_string();
    std::fs::create_dir_all(&project).unwrap();
    let (_source, team_id, _v1) = promote_learning_team(&c, &t, &project_str);

    // Run 1 and run 2 are both sufficient, but run 2 adds a third task shape. Pooling them
    // would rank model-a over model-b across different work mixes, which is not comparable.
    let run1 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "shapes a+b",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-1",
    );
    let retro1 = wait_retro(&c, &run1);
    assert_eq!(retro1["evidenceSufficiency"], "sufficient");
    let run2 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "shapes a+b+c",
        &[
            &["code", "shape-a"],
            &["code", "shape-b"],
            &["code", "shape-c"],
        ],
        "ok-2",
    );
    wait_retro(&c, &run2);

    assert!(wait_until(
        || profile_of(&c, &team_id)
            .get("profile")
            .map(|p| p["currentVersion"].as_i64() == Some(2))
            .unwrap_or(false),
        Duration::from_secs(10),
    ));
    let after_incomparable = profile_of(&c, &team_id);
    // The retry preference may still be learned (it is shape-agnostic), but the model ranking
    // across incomparable task shapes is withheld: modelPreferences stays empty.
    assert_eq!(after_incomparable["effectiveVersion"], 2);
    let v2 = &after_incomparable["profile"]["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["version"] == 2)
        .unwrap()
        .clone();
    assert_eq!(v2["config"]["modelPreferences"], json!({}));
    assert_eq!(
        v2["config"]["assignmentPreferences"]["retryStrategy"],
        "fresh_member_when_available"
    );
    let comparability = &v2["basis"]["comparability"];
    assert_eq!(comparability["comparableRuns"], 2);
    let impl_comp = comparability["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "implementer")
        .unwrap();
    assert_eq!(impl_comp["comparable"], false);
    assert!(impl_comp["reason"]
        .as_str()
        .unwrap()
        .contains("capability shapes"));
    // The evaluation trail keeps both runs as measurements even though the comparison is invalid.
    assert_eq!(
        after_incomparable["profile"]["evaluations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A later run restores the original shape set, but the pool still contains the
    // heterogeneous run: conservatively, model ranking stays blocked (no sliding window).
    let _run3 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "shapes a+b again",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-3",
    );
    wait_retro(&c, &_run3);
    let after_run3 = profile_of(&c, &team_id);
    assert_eq!(after_run3["effectiveVersion"], 2);
    assert_eq!(
        after_run3["profile"]["versions"].as_array().unwrap().len(),
        2
    );
    assert_eq!(after_run3["profile"]["pendingSuggestion"], Value::Null);
    // No model preference was ever written by the optimizer for this team.
    assert_eq!(
        after_run3["profile"]["versions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["config"]["modelPreferences"] == json!({})),
        true
    );
    let kinds = audit_kinds(&c, &team_id);
    assert_eq!(
        kinds.iter().filter(|k| k == &"profile.version_created").count(),
        1,
        "exactly one optimization version (retry-only) may exist"
    );
}

/// A run with limited evidence must not supply the second observation that would let the
/// optimizer prefer a model; only evidence-sufficient runs enter the comparison pool.
#[test]
fn limited_evidence_runs_are_excluded_from_model_evidence() {
    let t = TestRoot::new("team-learning-evidence");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let project = t.path.join("project-a");
    let project_str = project.to_string_lossy().to_string();
    std::fs::create_dir_all(&project).unwrap();
    let (_source, team_id, _v1) = promote_learning_team(&c, &t, &project_str);

    // Run 1: sufficient evidence; model-a completes first-pass, model-b needs a retry.
    let run1 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "sufficient run",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-1",
    );
    wait_retro(&c, &run1);

    // Run 2: only one completed task => evidenceSufficiency "limited". Its model-a
    // observation must NOT be pooled as reproduction evidence.
    let run2 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "limited run",
        &[&["code", "shape-a"]],
        "ok-2",
    );
    let retro2 = wait_retro(&c, &run2);
    assert_eq!(retro2["evidenceSufficiency"], "limited");
    assert!(wait_until(
        || profile_of(&c, &team_id)
            .get("profile")
            .map(|p| p["evaluations"].as_array().map(|e| e.len()) == Some(2))
            .unwrap_or(false),
        Duration::from_secs(10),
    ));
    let mid = profile_of(&c, &team_id);
    assert_eq!(mid["effectiveVersion"], 1, "limited run must not optimize");
    assert_eq!(mid["profile"]["pendingSuggestion"], Value::Null);
    let evaluations = mid["profile"]["evaluations"].as_array().unwrap();
    assert_eq!(evaluations[1]["retrospectiveId"], run2.as_str());
    assert_eq!(evaluations[1]["usableForOptimization"], false);
    assert_eq!(evaluations[0]["usableForOptimization"], true);

    // Run 3: sufficient and same shapes as run 1 => comparable reproduction evidence exists.
    let run3 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "reproducing run",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-3",
    );
    wait_retro(&c, &run3);
    assert!(wait_until(
        || profile_of(&c, &team_id)
            .get("profile")
            .map(|p| p["currentVersion"].as_i64() == Some(2))
            .unwrap_or(false),
        Duration::from_secs(10),
    ));
    let optimized = profile_of(&c, &team_id);
    let v2 = optimized["profile"]["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["version"] == 2)
        .unwrap();
    assert_eq!(v2["config"]["modelPreferences"]["implementer"], "model-a");
    let basis = &v2["basis"];
    assert_eq!(basis["comparability"]["comparableRuns"], 2);
    let ids = basis["retrospectiveIds"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().any(|id| id == run1.as_str()));
    assert!(ids.iter().any(|id| id == run3.as_str()));
    assert!(!ids.iter().any(|id| id == run2.as_str()));
    assert_eq!(basis["evidenceGate"]["requiredSufficiency"], "sufficient");
    // The limited run remains in the measurement trail, explicitly marked unusable.
    let evaluations = optimized["profile"]["evaluations"].as_array().unwrap();
    assert_eq!(evaluations.len(), 3);
    assert_eq!(evaluations[1]["usableForOptimization"], false);
    // Model policy seeded from the team's own models bounds what the optimizer may pick.
    let policy = &optimized["profile"]["modelPolicy"]["allowedModels"];
    assert!(policy
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "model-a" && true));
    assert!(policy.as_array().unwrap().iter().any(|m| m == "model-b"));
}

/// Suggestions that exceed the guardrails are refused and discarded safely; suggestions written
/// by older runtimes (without comparability metadata) still apply when their diff is within the
/// guardrails; running swarms keep their linked profile version; legacy team documents
/// materialize a safe baseline profile.
#[test]
fn guardrails_reject_unsafe_suggestions_and_handle_legacy_entries() {
    let t = TestRoot::new("team-learning-guardrails");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let project = t.path.join("project-a");
    let project_str = project.to_string_lossy().to_string();
    std::fs::create_dir_all(&project).unwrap();
    let (_source, team_id, v1_config) = promote_learning_team(&c, &t, &project_str);

    // Pin v1 and generate a real pending suggestion from two comparable runs.
    c.request(
        "team.profile.pin",
        json!({ "teamId": team_id, "version": 1, "reason": "freeze" }),
    )
    .unwrap();
    let run1 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "guardrail run 1",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-1",
    );
    wait_retro(&c, &run1);
    let run2 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "guardrail run 2",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-2",
    );
    wait_retro(&c, &run2);
    let suggestion = wait_pending_suggestion(&c, &team_id);
    assert_eq!(suggestion["proposedConfig"]["modelPreferences"]["implementer"], "model-a");

    // A running swarm links to version 1 before any new version exists.
    let running = c
        .request(
            "swarm.create",
            json!({
                "goal": "long-lived consumer",
                "autonomy": "guarded",
                "budgetCny": 5,
                "projectRoot": project_str,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = c
        .request("team.apply", json!({ "swarmId": running, "teamId": team_id }))
        .unwrap();
    assert_eq!(applied["teamProfileVersion"], 1);

    // Tampered suggestion: escalates model outside the team's authorized set, adds a
    // capability, weakens independent review, and changes topology. Applying must be refused.
    let mut tampered = suggestion.clone();
    tampered["proposedConfig"]["modelPreferences"]["implementer"] = json!("model-shadow");
    tampered["proposedConfig"]["topology"] = json!("hierarchical");
    let beta_idx = tampered["proposedConfig"]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .position(|r| r["name"] == "beta")
        .unwrap();
    tampered["proposedConfig"]["roles"][beta_idx]["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("deploy-prod"));
    tampered["proposedConfig"]["verification"]["requireIndependentReview"] = json!(false);
    let mut team = read_team_doc(&t, &team_id);
    team["profile"]["pendingSuggestion"] = tampered;
    write_team_doc(&t, &team_id, &team);
    let refused = c
        .request("team.profile.applySuggestion", json!({ "teamId": team_id }))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    let still = profile_of(&c, &team_id);
    assert_eq!(still["profile"]["currentVersion"], 1);
    assert_eq!(still["profile"]["versions"].as_array().unwrap().len(), 1);
    assert!(
        still["profile"]["pendingSuggestion"].is_object(),
        "a refused suggestion is retained for user inspection"
    );

    // Unpinning with applyPending discards the unsafe suggestion instead of applying or
    // hard-failing the unpin.
    let unpinned = c
        .request(
            "team.profile.unpin",
            json!({ "teamId": team_id, "applyPending": true }),
        )
        .unwrap();
    assert_eq!(unpinned["appliedVersion"], Value::Null);
    let after_discard = profile_of(&c, &team_id);
    assert_eq!(after_discard["profile"]["pinnedVersion"], Value::Null);
    assert_eq!(after_discard["profile"]["pendingSuggestion"], Value::Null);
    assert_eq!(after_discard["profile"]["currentVersion"], 1);
    assert!(audit_kinds(&c, &team_id)
        .iter()
        .any(|k| k == "profile.suggestion_discarded"));
    // Version 1 stayed immutable through the whole flow.
    assert_eq!(after_discard["profile"]["versions"][0]["config"], v1_config);

    // Old-runtime suggestion: no comparability metadata, but the diff itself (a model hint
    // for an already-authorized model) is within the guardrails, so it still applies.
    c.request(
        "team.profile.pin",
        json!({ "teamId": team_id, "version": 1, "reason": "re-freeze" }),
    )
    .unwrap();
    let run3 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "guardrail run 3",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-3",
    );
    wait_retro(&c, &run3);
    let _ = wait_pending_suggestion(&c, &team_id);
    let legacy_suggestion = json!({
        "baseVersion": 1,
        "proposedConfig": {
            "roles": v1_config["roles"],
            "topology": v1_config["topology"],
            "assignmentPreferences": v1_config["assignmentPreferences"],
            "modelPreferences": {"implementer": "model-a"},
            "verification": v1_config["verification"],
        },
        "diff": [{"path": "modelPreferences.implementer", "kind": "added", "to": "model-a"}],
        "basis": {"reason": "legacy optimizer output without comparability metadata"},
        "impactPrediction": "legacy suggestion",
        "evaluationWindow": {"runs": 2, "completedRuns": 0},
        "rollbackVersion": 1,
        "createdAtMs": 0,
    });
    let mut team = read_team_doc(&t, &team_id);
    team["profile"]["pendingSuggestion"] = legacy_suggestion;
    write_team_doc(&t, &team_id, &team);
    // The legacy suggestion is user-applied: unpin first (keeping the pending suggestion),
    // then apply it explicitly.
    c.request(
        "team.profile.unpin",
        json!({ "teamId": team_id, "applyPending": false }),
    )
    .unwrap();
    let applied_legacy = c
        .request("team.profile.applySuggestion", json!({ "teamId": team_id }))
        .unwrap();
    assert_eq!(applied_legacy["appliedVersion"], 2);
    let after_legacy = profile_of(&c, &team_id);
    assert_eq!(after_legacy["profile"]["currentVersion"], 2);
    let v2 = &after_legacy["profile"]["versions"][1];
    assert_eq!(v2["source"], "suggestion_applied");
    assert_eq!(v2["config"]["modelPreferences"]["implementer"], "model-a");
    // The legacy suggestion could only change the allowlisted fields: roles are untouched.
    assert_eq!(v2["config"]["roles"], v1_config["roles"]);
    assert_eq!(v2["config"]["verification"], v1_config["verification"]);
    assert_eq!(v2["config"]["topology"], v1_config["topology"]);
    // Version 1 remains byte-identical to the promoted baseline.
    assert_eq!(after_legacy["profile"]["versions"][0]["config"], v1_config);

    // The running swarm keeps its linked version 1: re-applying the team refuses to rewrite
    // it, and its members keep their original model hints.
    let reapply = c
        .request("team.apply", json!({ "swarmId": running, "teamId": team_id }))
        .unwrap_err();
    assert_eq!(reapply.code, ErrorCode::Conflict);
    let running_detail = c
        .request("swarm.get", json!({ "swarmId": running }))
        .unwrap();
    let beta = running_detail["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "beta")
        .unwrap();
    assert_eq!(beta["model"], "model-b");

    // Legacy team document without a profile: materializes a safe baseline, never crashes.
    let mut team = read_team_doc(&t, &team_id);
    team.as_object_mut().unwrap().remove("profile");
    write_team_doc(&t, &team_id, &team);
    let legacy_applied = c
        .request("team.apply", json!({ "swarmId": running, "teamId": team_id }))
        .unwrap_err();
    // Re-applying the now-legacy team to the running swarm conflicts on the recorded
    // version (0 baseline vs stored 2), never silently rewriting the running profile.
    assert_eq!(legacy_applied.code, ErrorCode::Conflict);
    let consumer2 = c
        .request(
            "swarm.create",
            json!({
                "goal": "legacy consumer",
                "autonomy": "guarded",
                "budgetCny": 5,
                "projectRoot": project_str,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let legacy_link = c
        .request("team.apply", json!({ "swarmId": consumer2, "teamId": team_id }))
        .unwrap();
    assert_eq!(legacy_link["teamProfileVersion"], 0);
    let legacy_profile = profile_of(&c, &team_id);
    assert_eq!(legacy_profile["effectiveVersion"], 0);
    assert_eq!(legacy_profile["profile"], Value::Null);
    let run4 = run_linked_team_tasks(
        &c,
        &team_id,
        &project_str,
        "post-legacy run",
        &[&["code", "shape-a"], &["code", "shape-b"]],
        "ok-4",
    );
    wait_retro(&c, &run4);
    assert!(wait_until(
        || profile_of(&c, &team_id)
            .get("profile")
            .map(|p| p["currentVersion"].as_i64() == Some(2))
            .unwrap_or(false),
        Duration::from_secs(10),
    ));
    let rematerialized = profile_of(&c, &team_id);
    let versions = rematerialized["profile"]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["source"], "baseline");
    assert_eq!(versions[1]["source"], "retrospective_optimization");
    // The materialized baseline restores the legacy roles (model-b preserved on beta) and
    // the optimization only lifts already-authorized models.
    assert!(versions[0]["config"]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "beta" && r["model"] == "model-b"));
    assert_eq!(
        versions[1]["config"]["modelPreferences"]["implementer"],
        "model-a"
    );
    assert_eq!(rematerialized["profile"]["modelPolicy"]["allowedModels"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| ["model-a", "model-b", "review-model"].contains(&m.as_str().unwrap())),
        true);
}
