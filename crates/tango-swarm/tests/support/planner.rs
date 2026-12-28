mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn start(tag: &str) -> (TestRoot, RunningServer, Client) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let client = Client::connect_local(&root).unwrap();
    (t, srv, client)
}

#[test]
fn create_with_auto_plan_builds_dependency_aware_software_dag() {
    let (_t, srv, c) = start("plan-auto");
    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "add feature X",
                "autonomy": "guarded",
                "budgetCny": 20,
                "autoPlan": true,
                "acceptance": [{"text": "feature X works"}],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    let planned = created["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 2);
    let implement_id = planned[0]["taskId"].as_str().unwrap().to_string();
    let verify_id = planned[1]["taskId"].as_str().unwrap().to_string();
    assert!(planned[0]["title"].as_str().unwrap().contains("Implement"));
    assert!(planned[1]["title"].as_str().unwrap().contains("Verify"));
    assert_eq!(planned[1]["dependsOn"][0], implement_id);

    // Root task is ready even without members; dependent verification stays pending.
    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let task_row = |id: &str| {
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["taskId"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(task_row(&implement_id)["status"], "ready");
    assert_eq!(task_row(&verify_id)["status"], "pending");

    // Adding an idle code-capable member dispatches the implementation task.
    let _implementer = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "impl",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let row = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["taskId"] == implement_id.as_str())
        .unwrap();
    assert_eq!(row["status"], "assigned");

    // Explicit plan via swarm.plan with parallel roots and a shared dependency.
    let swarm2 = c
        .request("swarm.create", json!({ "goal": "parallel feature" }))
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let plan = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [
                    {"ref": "api", "title": "build API", "requiredCapabilities": ["code"]},
                    {"ref": "ui", "title": "build UI", "requiredCapabilities": ["code"]},
                    {
                        "ref": "tests",
                        "title": "test both",
                        "risk": "low",
                        "requiredCapabilities": ["test"],
                        "dependsOn": ["api", "ui"],
                    }
                ],
            }),
        )
        .unwrap();
    let planned = plan["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 3);
    let api_id = planned[0]["taskId"].as_str().unwrap().to_string();
    let ui_id = planned[1]["taskId"].as_str().unwrap().to_string();
    let tests_id = planned[2]["taskId"].as_str().unwrap().to_string();
    assert_eq!(planned[2]["dependsOn"], json!([api_id, ui_id]));
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm2, "limit": 100 }))
        .unwrap();
    assert!(audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "swarm.planned"));

    // Invalid plans are rejected atomically (no partial tasks created).
    let error = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [
                    {"ref": "a", "title": "first"},
                    {"ref": "b", "title": "second", "dependsOn": ["missing"]}
                ],
            }),
        )
        .unwrap_err();
    assert_eq!(error.code, tango_swarm::protocol::ErrorCode::NotFound);
    let after = c
        .request("task.list", json!({ "swarmId": swarm2 }))
        .unwrap();
    assert_eq!(after["tasks"].as_array().unwrap().len(), 3);
    let duplicate = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm2,
                "tasks": [{"ref": "x", "title": "a"}, {"ref": "x", "title": "b"}],
            }),
        )
        .unwrap_err();
    assert_eq!(duplicate.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let _ = tests_id;

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

fn normalized_preview_plan(preview: &Value) -> Vec<Value> {
    preview["planPreview"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| {
            json!({
                "ref": task["ref"],
                "title": task["title"],
                "description": task["description"],
                "risk": task["risk"],
                "priority": task["priority"],
                "requiredCapabilities": task["requiredCapabilities"],
                "acceptance": task["acceptance"],
                "dependsOn": task["dependsOn"],
                "maxAttempts": task["maxAttempts"],
            })
        })
        .collect()
}

fn normalized_stored_plan(c: &Client, response: &Value) -> Vec<Value> {
    let rows = response["tasks"].as_array().unwrap();
    let id_to_ref: std::collections::HashMap<String, String> = rows
        .iter()
        .map(|row| {
            (
                row["taskId"].as_str().unwrap().to_string(),
                row["ref"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    rows.iter()
        .map(|row| {
            let detail = c
                .request("task.get", json!({ "taskId": row["taskId"] }))
                .unwrap();
            let task = &detail["task"];
            let depends_on: Vec<String> = detail["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|dep| {
                    id_to_ref
                        .get(dep.as_str().unwrap())
                        .cloned()
                        .unwrap_or_else(|| dep.as_str().unwrap().to_string())
                })
                .collect();
            json!({
                "ref": row["ref"],
                "title": task["title"],
                "description": task["description"],
                "risk": task["risk"],
                "priority": task["priority"],
                "requiredCapabilities": task["requiredCapabilities"],
                "acceptance": task["acceptance"],
                "dependsOn": depends_on,
                "maxAttempts": task["maxAttempts"],
            })
        })
        .collect()
}

fn assert_research_dag(plan: &[Value]) {
    let refs: Vec<&str> = plan
        .iter()
        .map(|task| task["ref"].as_str().unwrap())
        .collect();
    assert_eq!(refs, vec!["research", "analyze", "review", "verify"]);
    let caps: Vec<Vec<&str>> = plan
        .iter()
        .map(|task| {
            task["requiredCapabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|cap| cap.as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(
        caps,
        vec![
            vec!["research"],
            vec!["analysis"],
            vec!["review"],
            vec!["review"],
        ]
    );
    let deps: Vec<Vec<&str>> = plan
        .iter()
        .map(|task| {
            task["dependsOn"]
                .as_array()
                .unwrap()
                .iter()
                .map(|dep| dep.as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(
        deps,
        vec![
            Vec::<&str>::new(),
            vec!["research"],
            vec!["analyze"],
            vec!["review"],
        ]
    );
    for task in plan {
        for cap in task["requiredCapabilities"].as_array().unwrap() {
            assert!(
                !matches!(cap.as_str().unwrap(), "code" | "test"),
                "research plan must not request code/test: {cap}"
            );
        }
    }
}

#[test]
fn research_template_define_create_and_plan_share_general_dag_without_git() {
    let (_t, srv, c) = start("plan-research");
    let goal = "competitive market analysis for a developer tool";
    let params = json!({
        "goal": goal,
        "templateId": "research-analysis",
        "autonomy": "guarded",
        "budgetCny": 15,
        "acceptance": [{"text": "report cites sources and dates"}],
    });
    let preview = c.request("swarm.define", params.clone()).unwrap();
    assert_eq!(preview["definition"]["templateId"], "research-analysis");
    assert_eq!(preview["definition"]["templateVersion"], 1);
    assert_eq!(preview["definition"]["autoPlan"], true);
    assert_eq!(preview["planPreview"].as_array().unwrap().len(), 4);
    let preview_plan = normalized_preview_plan(&preview);
    assert_research_dag(&preview_plan);

    let created = c.request("swarm.create", params).unwrap();
    assert_eq!(created["template"]["id"], "research-analysis");
    assert_eq!(created["template"]["roles"], preview["template"]["roles"]);
    assert_eq!(created["integrationBranch"], Value::Null);
    let created_plan = normalized_stored_plan(&c, &created);
    assert_eq!(created_plan, preview_plan, "define/create plan preview parity");
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(detail["swarm"]["integrationBranch"], Value::Null);
    let worktrees = c.request("worktree.list", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(worktrees["worktrees"], json!([]));
    let integration = c.request("integration.list", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(integration["queue"], json!([]));
    let tasks = c.request("task.list", json!({ "swarmId": swarm_id })).unwrap();
    for task in tasks["tasks"].as_array().unwrap() {
        assert_eq!(task["branch"], Value::Null);
        assert_eq!(task["worktreePath"], Value::Null);
    }
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    for kind in [
        "worktree.created",
        "worktree.create",
        "integration.queued",
        "integration.merged",
    ] {
        assert!(
            !events.iter().any(|event| event["kind"] == kind),
            "unexpected git/integration event {kind}: {events:?}"
        );
    }

    // swarm.plan uses the stored research template's plan strategy by default.
    let planned = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "templateId": "research-analysis",
                "autoPlan": false,
                "autonomy": "guarded",
                "budgetCny": 15,
                "acceptance": [{"text": "report cites sources and dates"}],
            }),
        )
        .unwrap();
    assert_eq!(planned["tasks"], json!([]));
    let planned_id = planned["swarmId"].as_str().unwrap();
    let plan = c
        .request("swarm.plan", json!({ "swarmId": planned_id }))
        .unwrap();
    assert_eq!(plan["mode"], "research");
    assert_eq!(plan["tasks"].as_array().unwrap().len(), 4);
    let plan_plan = normalized_stored_plan(&c, &plan);
    assert_eq!(plan_plan, preview_plan, "create/swarm.plan parity");
    let planned_detail = c
        .request("swarm.get", json!({ "swarmId": planned_id }))
        .unwrap();
    assert_eq!(planned_detail["swarm"]["integrationBranch"], Value::Null);
    let planned_integration = c
        .request("integration.list", json!({ "swarmId": planned_id }))
        .unwrap();
    assert_eq!(planned_integration["queue"], json!([]));

    // Explicit mode works on a non-template swarm and rejects unknown modes.
    let generic = c
        .request(
            "swarm.create",
            json!({
                "goal": "organize the quarterly planning notes",
                "autonomy": "guarded",
                "budgetCny": 5,
            }),
        )
        .unwrap();
    let generic_id = generic["swarmId"].as_str().unwrap();
    let explicit = c
        .request(
            "swarm.plan",
            json!({ "swarmId": generic_id, "mode": "research" }),
        )
        .unwrap();
    assert_eq!(explicit["mode"], "research");
    assert_eq!(explicit["tasks"].as_array().unwrap().len(), 4);
    let define_explicit = c
        .request(
            "swarm.define",
            json!({ "goal": "organize the quarterly planning notes", "mode": "research" }),
        )
        .unwrap();
    assert_eq!(define_explicit["definition"]["mode"], "research");
    let defined_plan = normalized_preview_plan(&define_explicit);
    assert_research_dag(&defined_plan);
    let define_created = c
        .request(
            "swarm.create",
            define_explicit["definition"].clone(),
        )
        .unwrap();
    assert_eq!(
        normalized_stored_plan(&c, &define_created),
        defined_plan,
        "define definition must reproduce the same plan on create"
    );
    let invalid_mode = c
        .request(
            "swarm.plan",
            json!({ "swarmId": generic_id, "mode": "not-a-mode" }),
        )
        .unwrap_err();
    assert_eq!(
        invalid_mode.code,
        tango_swarm::protocol::ErrorCode::InvalidRequest
    );
    let mode_with_tasks = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": generic_id,
                "mode": "research",
                "tasks": [{"ref": "x", "title": "explicit"}],
            }),
        )
        .unwrap_err();
    assert_eq!(
        mode_with_tasks.code,
        tango_swarm::protocol::ErrorCode::InvalidRequest
    );

    // Software stays the default for non-template swarms.
    let software_plan = c
        .request("swarm.plan", json!({ "swarmId": generic_id }))
        .unwrap();
    assert_eq!(software_plan["mode"], "software");
    let software_tasks = c
        .request("task.list", json!({ "swarmId": generic_id }))
        .unwrap();
    let software_caps: Vec<String> = software_tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|task| {
            task["requiredCapabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|cap| cap.as_str().unwrap().to_string())
        })
        .collect();
    assert!(software_caps.contains(&"code".to_string()), "{software_caps:?}");
    assert!(software_caps.contains(&"test".to_string()), "{software_caps:?}");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn scenario_templates_plan_the_shared_research_dag_with_plan_and_parity() {
    let (_t, srv, c) = start("plan-scenarios");
    let scenarios = [
        ("documentation", "write the operator manual for the billing dashboard"),
        ("localization", "translate the release notes into Japanese"),
        ("product-planning", "draft the H1 product roadmap and requirements"),
        ("operations", "write the postmortem for the database outage"),
    ];
    for (template_id, goal) in scenarios {
        let created = c
            .request(
                "swarm.create",
                json!({
                    "goal": goal,
                    "templateId": template_id,
                    "autonomy": "guarded",
                    "budgetCny": 20,
                    "acceptance": [{"text": "deliverable cites sources"}],
                }),
            )
            .unwrap();
        assert_eq!(created["template"]["id"], template_id);
        assert_eq!(created["integrationBranch"], Value::Null, "{template_id}");
        assert_research_dag(&normalized_stored_plan(&c, &created));
    }

    // swarm.plan with autoPlan disabled still uses the scenario template's research strategy.
    let deferred = c
        .request(
            "swarm.create",
            json!({
                "goal": "produce the postmortem for the queue outage",
                "templateId": "operations",
                "autoPlan": false,
                "autonomy": "guarded",
                "budgetCny": 20,
            }),
        )
        .unwrap();
    assert_eq!(deferred["tasks"], json!([]));
    let deferred_id = deferred["swarmId"].as_str().unwrap();
    let planned = c
        .request("swarm.plan", json!({ "swarmId": deferred_id }))
        .unwrap();
    assert_eq!(planned["mode"], "research");
    assert_eq!(planned["tasks"].as_array().unwrap().len(), 4);
    assert_research_dag(&normalized_stored_plan(&c, &planned));

    // swarm.define and swarm.create share the exact scenario DAG and roles.
    let params = json!({
        "goal": "draft the H2 product roadmap and requirements",
        "templateId": "product-planning",
        "autonomy": "guarded",
        "budgetCny": 25,
        "acceptance": [{"text": "priorities cite evidence"}],
    });
    let preview = c.request("swarm.define", params.clone()).unwrap();
    assert_eq!(preview["definition"]["templateId"], "product-planning");
    assert_eq!(preview["definition"]["templateVersion"], 1);
    assert_eq!(preview["definition"]["autoPlan"], true);
    let preview_plan = normalized_preview_plan(&preview);
    assert_research_dag(&preview_plan);
    let created = c.request("swarm.create", params).unwrap();
    assert_eq!(created["template"]["id"], "product-planning");
    assert_eq!(created["template"]["roles"], preview["template"]["roles"]);
    assert_eq!(
        normalized_stored_plan(&c, &created),
        preview_plan,
        "define/create scenario plan parity"
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
