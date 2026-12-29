mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::process::Command;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

#[test]
fn software_project_waits_for_worker_before_spending_attempt() {
    let t = TestRoot::new("software-ready");
    let root = SwarmRoot::at(&t.path);
    let _srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let created = c.request("swarm.create", json!({
        "goal":"fix UI", "templateId":"software-delivery", "projectRoot":t.path
    })).unwrap();
    assert_eq!(created["workerAction"], "swarm launch");
    let query = json!({"swarmId":created["swarmId"]});
    let detail = || c.request("swarm.get", query.clone()).unwrap();
    let initial = detail();
    assert!(initial["tasks"].as_array().unwrap().iter().all(|t| t["attempt"] == 0));
    let implementer = initial["members"].as_array().unwrap().iter().find(|m| m["role"] == "implementer").unwrap();
    c.request("member.heartbeat", json!({"memberId":implementer["memberId"]})).unwrap();
    assert!(detail()["tasks"].as_array().unwrap().iter().any(|t| t["attempt"] == 1 && t["status"] == "assigned"));
}

#[test]
fn software_template_catalog_selects_roles_plan_and_respects_overrides() {
    let t = TestRoot::new("templates");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let listed = c.request("template.list", json!({})).unwrap();
    let templates = listed["templates"].as_array().unwrap();
    let software = templates
        .iter()
        .find(|tpl| tpl["id"] == "software-delivery")
        .expect("software-delivery template");
    assert_eq!(software["version"], 1);
    assert_eq!(software["source"], "builtin");
    assert_eq!(software["autoPlan"], true);
    assert_eq!(software["planStrategy"], "software");
    assert_eq!(software["maxConcurrency"], 3);
    assert_eq!(software["roles"].as_array().unwrap().len(), 3);

    let shown = c
        .request("template.get", json!({ "templateId": "software-delivery" }))
        .unwrap();
    assert_eq!(shown["template"]["topology"], "adaptiveHybrid");
    let missing = c
        .request("template.get", json!({ "templateId": "missing-template" }))
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);

    // Automatic selection picks the software template and applies its team + DAG defaults.
    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "实现用户登录功能并补充测试",
                "autonomy": "guarded",
                "templateId": "auto",
                "acceptance": [{"text": "login works"}],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    assert_eq!(created["template"]["id"], "software-delivery");
    assert_eq!(created["template"]["version"], 1);
    assert_eq!(created["template"]["members"].as_array().unwrap().len(), 3);
    assert_eq!(created["tasks"].as_array().unwrap().len(), 2);

    let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    let swarm = &detail["swarm"];
    assert_eq!(swarm["templateId"], "software-delivery");
    assert_eq!(swarm["templateVersion"], 1);
    assert_eq!(swarm["budgetCny"], 50.0);
    assert_eq!(swarm["maxConcurrency"], 3);
    assert_eq!(swarm["maxAttempts"], 3);
    assert_eq!(swarm["topology"], "adaptiveHybrid");
    let members = detail["members"].as_array().unwrap();
    assert_eq!(members.len(), 3);
    let implementer = members
        .iter()
        .find(|m| m["role"] == "implementer")
        .unwrap();
    assert_eq!(implementer["capabilities"], json!(["code"]));
    assert_eq!(implementer["status"], "busy");
    assert!(members.iter().any(|m| m["role"] == "tester"));
    assert!(members.iter().any(|m| m["role"] == "reviewer"));

    let tasks = c.request("task.list", json!({ "swarmId": swarm_id })).unwrap();
    let task_rows = tasks["tasks"].as_array().unwrap();
    let implement_task = task_rows
        .iter()
        .find(|task| task["title"].as_str().unwrap().starts_with("Implement:"))
        .unwrap();
    let verify_task = task_rows
        .iter()
        .find(|task| task["title"].as_str().unwrap().starts_with("Verify:"))
        .unwrap();
    assert_eq!(implement_task["status"], "assigned");
    assert_eq!(verify_task["status"], "pending");

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 200 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in ["template.applied", "member.added", "swarm.planned", "task.created"] {
        assert!(kinds.contains(&expected.to_string()), "{kinds:?}");
    }

    // Explicit settings win over template defaults; autoTeam/autoPlan can be disabled.
    let custom = c
        .request(
            "swarm.create",
            json!({
                "goal": "small refactor",
                "templateId": "software-delivery",
                "budgetCny": 7,
                "maxConcurrency": 1,
                "maxAttempts": 2,
                "topology": "hierarchical",
                "autoPlan": false,
                "autoTeam": false,
            }),
        )
        .unwrap();
    let custom_id = custom["swarmId"].as_str().unwrap().to_string();
    assert_eq!(custom["template"]["members"].as_array().unwrap().len(), 0);
    assert_eq!(custom["tasks"].as_array().unwrap().len(), 0);
    let custom_detail = c.request("swarm.get", json!({ "swarmId": custom_id })).unwrap();
    assert_eq!(custom_detail["swarm"]["budgetCny"], 7.0);
    assert_eq!(custom_detail["swarm"]["maxConcurrency"], 1);
    assert_eq!(custom_detail["swarm"]["maxAttempts"], 2);
    assert_eq!(custom_detail["swarm"]["topology"], "hierarchical");
    assert_eq!(custom_detail["swarm"]["templateVersion"], 1);
    assert_eq!(custom_detail["members"].as_array().unwrap().len(), 0);

    // Version mismatch and unmatched automatic selection fail clearly.
    let wrong_version = c
        .request(
            "swarm.create",
            json!({
                "goal": "feature",
                "templateId": "software-delivery",
                "templateVersion": 99,
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_version.code, tango_swarm::protocol::ErrorCode::Conflict);
    let unmatched = c
        .request(
            "swarm.create",
            json!({ "goal": "write a haiku about autumn", "templateId": "auto" }),
        )
        .unwrap_err();
    assert_eq!(unmatched.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();

    // CLI catalog inspection and template-based creation.
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let cli_root = SwarmRoot::at(t.path.join("cli-runtime"));
    let run_cli = |args: &[&str]| -> std::process::Output {
        Command::new(bin())
            .args(args)
            .arg("--root")
            .arg(cli_root.path())
            .env("TANGO_HOME", &home)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let out = run_cli(&["template", "list", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let list_text = String::from_utf8_lossy(&out.stdout);
    assert!(list_text.contains("software-delivery"), "{list_text}");
    let out = run_cli(&["template", "show", "software-delivery", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["template"]["id"], "software-delivery");
    let out = run_cli(&[
        "swarm",
        "create",
        "--goal",
        "build a CLI feature",
        "--template",
        "software-delivery",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(created["template"]["id"], "software-delivery");
    assert_eq!(created["tasks"].as_array().unwrap().len(), 2);
    let _ = run_cli(&["stop"]);
}

#[test]
fn user_and_project_template_catalogs_override_and_reject_permission_expansion() {
    let t = TestRoot::new("templates-files");
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    std::fs::create_dir_all(root_path.join("templates")).unwrap();
    std::fs::write(
        root_path.join("templates").join("custom-ops.json"),
        r#"{
          "id": "custom-ops",
          "version": 1,
          "name": "Custom ops team",
          "description": "ops audit review",
          "tags": ["ops", "audit"],
          "maxConcurrency": 2,
          "maxAttempts": 2,
          "suggestedBudgetCny": 15,
          "autoPlan": true,
          "roles": [
            {"role": "builder", "name": "builder", "capabilities": ["code"]},
            {"role": "auditor", "name": "auditor", "capabilities": ["review"]}
          ]
        }"#,
    )
    .unwrap();
    // User override of the built-in id at a newer version.
    std::fs::write(
        root_path.join("templates").join("software-v2.json"),
        r#"{
          "id": "software-delivery",
          "version": 2,
          "name": "User software override",
          "roles": [{"role": "implementer", "capabilities": ["code"]}],
          "maxConcurrency": 1
        }"#,
    )
    .unwrap();

    let project = t.path.join("project");
    let project_templates = project.join(".tango").join("swarm-templates");
    std::fs::create_dir_all(&project_templates).unwrap();
    std::fs::write(
        project_templates.join("web.json"),
        r#"{
          "id": "web-delivery",
          "version": 2,
          "tags": ["web"],
          "suggestedBudgetCny": 250,
          "roles": [
            {"role": "implementer", "capabilities": ["code"]},
            {"role": "reviewer", "capabilities": ["review"]}
          ]
        }"#,
    )
    .unwrap();
    std::fs::write(
        project_templates.join("software-override.json"),
        r#"{
          "id": "software-delivery",
          "version": 2,
          "name": "Project software override",
          "roles": [{"role": "implementer", "capabilities": ["code"]}],
          "maxConcurrency": 1
        }"#,
    )
    .unwrap();

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let listed = c.request("template.list", json!({})).unwrap();
    let templates = listed["templates"].as_array().unwrap();
    assert!(templates.iter().any(|tpl| tpl["id"] == "custom-ops" && tpl["source"] == "user"));
    let software = templates
        .iter()
        .filter(|tpl| tpl["id"] == "software-delivery")
        .max_by_key(|tpl| tpl["version"].as_i64().unwrap_or(0))
        .unwrap();
    assert_eq!(software["version"], 2);
    assert_eq!(software["source"], "user");
    assert_eq!(software["name"], "User software override");
    assert!(!templates.iter().any(|tpl| tpl["id"] == "web-delivery"));

    let v1 = c
        .request(
            "template.get",
            json!({ "templateId": "software-delivery", "version": 1 }),
        )
        .unwrap();
    assert_eq!(v1["template"]["source"], "builtin");
    assert_eq!(v1["template"]["roles"].as_array().unwrap().len(), 3);

    let with_project = c
        .request("template.list", json!({ "projectRoot": project.display().to_string() }))
        .unwrap();
    let proj_templates = with_project["templates"].as_array().unwrap();
    let web = proj_templates
        .iter()
        .find(|tpl| tpl["id"] == "web-delivery")
        .expect("project template");
    assert_eq!(web["source"], "project");
    assert_eq!(web["version"], 2);
    let project_software = proj_templates
        .iter()
        .filter(|tpl| tpl["id"] == "software-delivery")
        .max_by_key(|tpl| tpl["version"].as_i64().unwrap_or(0))
        .unwrap();
    assert_eq!(project_software["source"], "project");
    assert_eq!(project_software["name"], "Project software override");

    // Automatic keyword selection can pick a user template.
    let selected = c
        .request(
            "swarm.create",
            json!({ "goal": "run an ops audit", "templateId": "auto" }),
        )
        .unwrap();
    assert_eq!(selected["template"]["id"], "custom-ops");
    assert_eq!(selected["template"]["version"], 1);
    assert_eq!(selected["template"]["members"].as_array().unwrap().len(), 2);
    let selected_id = selected["swarmId"].as_str().unwrap().to_string();
    let detail = c.request("swarm.get", json!({ "swarmId": selected_id })).unwrap();
    assert_eq!(detail["swarm"]["budgetCny"], 15.0);
    assert_eq!(detail["swarm"]["maxConcurrency"], 2);
    assert_eq!(detail["swarm"]["maxAttempts"], 2);
    assert_eq!(detail["swarm"]["templateVersion"], 1);

    // Project templates are opt-in by projectRoot; large suggested budgets need explicit approval.
    let no_budget = c
        .request(
            "swarm.create",
            json!({
                "goal": "build a web app",
                "templateId": "web-delivery",
                "projectRoot": project.display().to_string(),
            }),
        )
        .unwrap_err();
    assert_eq!(no_budget.code, tango_swarm::protocol::ErrorCode::Conflict);
    let approved = c
        .request(
            "swarm.create",
            json!({
                "goal": "build a web app",
                "templateId": "web-delivery",
                "projectRoot": project.display().to_string(),
                "budgetCny": 250,
            }),
        )
        .unwrap();
    assert_eq!(approved["template"]["id"], "web-delivery");
    assert_eq!(approved["template"]["version"], 2);
    let approved_detail = c
        .request("swarm.get", json!({ "swarmId": approved["swarmId"] }))
        .unwrap();
    assert_eq!(approved_detail["swarm"]["budgetCny"], 250.0);
    assert_eq!(approved_detail["swarm"]["templateId"], "web-delivery");

    // A project template cannot smuggle directory/tool grants or credentials.
    std::fs::write(
        project_templates.join("bad-permission.json"),
        r#"{
          "id": "bad-permission",
          "version": 1,
          "allowedDirs": ["/"],
          "roles": [{"role": "implementer", "capabilities": ["code"]}]
        }"#,
    )
    .unwrap();
    let denied = c
        .request("template.list", json!({ "projectRoot": project.display().to_string() }))
        .unwrap_err();
    assert_eq!(denied.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    assert!(denied.message.contains("unknown field"), "{}", denied.message);
    std::fs::remove_file(project_templates.join("bad-permission.json")).unwrap();
    let unknown_role_field = project_templates.join("bad-role.json");
    std::fs::write(
        &unknown_role_field,
        r#"{
          "id": "bad-role",
          "version": 1,
          "roles": [{"role": "implementer", "grants": ["shell"]}]
        }"#,
    )
    .unwrap();
    let denied_role = c
        .request("template.list", json!({ "projectRoot": project.display().to_string() }))
        .unwrap_err();
    assert_eq!(denied_role.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    std::fs::remove_file(&unknown_role_field).unwrap();

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn research_goal_matches_non_code_template_and_export_import_is_validated() {
    let t = TestRoot::new("templates-research");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let listed = c.request("template.list", json!({})).unwrap();
    let research = listed["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "research-analysis")
        .expect("research-analysis template");
    assert_eq!(research["autoPlan"], true);
    assert_eq!(research["planStrategy"], "research");
    let roles = research["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 3);
    let role_caps = |role: &str| {
        roles
            .iter()
            .find(|r| r["role"] == role)
            .unwrap_or_else(|| panic!("missing role {role}: {roles:?}"))["capabilities"]
            .clone()
    };
    assert_eq!(role_caps("researcher"), json!(["research"]));
    assert_eq!(role_caps("analyst"), json!(["analysis"]));
    assert_eq!(role_caps("reviewer"), json!(["review"]));

    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": "competitive market analysis for a developer tool",
                "templateId": "auto",
                "budgetCny": 15,
            }),
        )
        .unwrap();
    assert_eq!(created["template"]["id"], "research-analysis", "{created}");
    assert_eq!(created["template"]["roles"].as_array().unwrap().len(), 3);
    assert_eq!(created["integrationBranch"], Value::Null, "{created}");
    let swarm_id = created["swarmId"].as_str().unwrap();
    let planned = created["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 4, "{planned:?}");
    let refs: Vec<&str> = planned
        .iter()
        .map(|task| task["ref"].as_str().unwrap())
        .collect();
    assert_eq!(refs, vec!["research", "analyze", "review", "verify"]);
    let task_id = |index: usize| planned[index]["taskId"].as_str().unwrap().to_string();
    assert_eq!(planned[0]["dependsOn"], json!([]));
    assert_eq!(planned[1]["dependsOn"], json!([task_id(0)]));
    assert_eq!(planned[2]["dependsOn"], json!([task_id(1)]));
    assert_eq!(planned[3]["dependsOn"], json!([task_id(2)]));
    let stored = c.request("task.list", json!({ "swarmId": swarm_id })).unwrap();
    let stored_tasks = stored["tasks"].as_array().unwrap();
    assert_eq!(stored_tasks.len(), 4);
    let mut caps_seen = std::collections::BTreeSet::new();
    for task in stored_tasks {
        for cap in task["requiredCapabilities"].as_array().unwrap() {
            let cap = cap.as_str().unwrap().to_string();
            assert!(
                matches!(cap.as_str(), "research" | "analysis" | "review"),
                "unexpected research capability {cap}"
            );
            caps_seen.insert(cap);
        }
        assert_eq!(task["branch"], Value::Null);
        assert_eq!(task["worktreePath"], Value::Null);
    }
    assert_eq!(
        caps_seen.into_iter().collect::<Vec<_>>(),
        vec!["analysis", "research", "review"]
    );
    let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(detail["swarm"]["integrationBranch"], Value::Null);
    let members = detail["members"].as_array().unwrap();
    assert_eq!(members.len(), 3);
    assert!(members.iter().any(|m| m["role"] == "reviewer" && m["capabilities"] == json!(["review"])));
    let worktrees = c.request("worktree.list", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(worktrees["worktrees"], json!([]));
    let integration = c.request("integration.list", json!({ "swarmId": swarm_id })).unwrap();
    assert_eq!(integration["queue"], json!([]));
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    for kind in ["worktree.created", "integration.queued", "integration.merged"] {
        assert!(
            !events.iter().any(|event| event["kind"] == kind),
            "unexpected {kind}: {events:?}"
        );
    }

    let exported = c
        .request("template.export", json!({"templateId": "research-analysis"}))
        .unwrap();
    assert_eq!(exported["metadataOnly"], true);
    assert_eq!(exported["template"]["id"], "research-analysis");
    assert_eq!(exported["template"]["planStrategy"], "research");
    let mut imported = exported["template"].clone();
    imported["id"] = json!("custom-research");
    imported["version"] = json!(1);
    let result = c
        .request("template.import", json!({"template": imported}))
        .unwrap();
    assert_eq!(result["imported"], true);
    assert_eq!(result["template"]["source"], "user");
    assert_eq!(result["template"]["planStrategy"], "research");
    // Permission expansion fields are rejected by the same validation.
    let mut bad = exported["template"].clone();
    bad["id"] = json!("evil");
    bad["allowedDirs"] = json!(["/"]);
    let err = c
        .request("template.import", json!({"template": bad}))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let mut bad_strategy = exported["template"].clone();
    bad_strategy["id"] = json!("evil-strategy");
    bad_strategy["planStrategy"] = json!("unbounded");
    let err = c
        .request("template.import", json!({"template": bad_strategy}))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    c.request("runtime.shutdown", json!({"graceMs": 500}))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn non_coding_scenarios_match_distinctly_without_code_capabilities_or_permissions() {
    let t = TestRoot::new("templates-scenarios");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    // Catalog shape: every non-coding scenario is builtin, versioned at 1, uses the
    // research strategy, and never declares code/test capabilities.
    let listed = c.request("template.list", json!({})).unwrap();
    let templates = listed["templates"].as_array().unwrap();
    let scenario_expectations = [
        ("research-analysis", "Research and analysis team", 20.0, 2),
        ("documentation", "Documentation team", 15.0, 2),
        ("localization", "Localization team", 15.0, 2),
        ("product-planning", "Product planning team", 25.0, 3),
        ("operations", "Operations team", 20.0, 3),
    ];
    let non_code_caps = ["research", "analysis", "review"];
    for (id, name, budget, concurrency) in scenario_expectations {
        let scenario = templates
            .iter()
            .find(|tpl| tpl["id"] == id && tpl["version"] == 1)
            .unwrap_or_else(|| panic!("missing builtin scenario template {id}"));
        assert_eq!(scenario["source"], "builtin", "{id}");
        assert_eq!(scenario["name"], name, "{id}");
        assert_eq!(scenario["planStrategy"], "research", "{id}");
        assert_eq!(scenario["autoPlan"], true, "{id}");
        assert_eq!(scenario["suggestedBudgetCny"], budget, "{id}");
        assert_eq!(scenario["maxConcurrency"], concurrency, "{id}");
        let roles = scenario["roles"].as_array().unwrap();
        assert_eq!(roles.len(), 3, "{id}");
        for role in roles {
            for cap in role["capabilities"].as_array().unwrap() {
                assert!(
                    non_code_caps.contains(&cap.as_str().unwrap()),
                    "scenario {id} role {} declares non-research capability {cap}",
                    role["role"]
                );
            }
        }
    }

    // Distinct automatic matching: each scenario goal selects its own template —
    // never software-delivery and never a different scenario.
    let scenario_goals = [
        (
            "write the operator manual and documentation for the new dashboard",
            "documentation",
        ),
        (
            "translate the onboarding emails into German for localization",
            "localization",
        ),
        (
            "draft the Q1 product roadmap and requirements planning",
            "product-planning",
        ),
        (
            "incident postmortem for the payment outage operations review",
            "operations",
        ),
    ];
    let mut selected_ids = Vec::new();
    for (goal, expected_id) in scenario_goals {
        let created = c
            .request(
                "swarm.create",
                json!({ "goal": goal, "templateId": "auto" }),
            )
            .unwrap();
        assert_eq!(created["template"]["id"], expected_id, "goal: {goal}");
        assert_eq!(created["template"]["version"], 1, "goal: {goal}");
        selected_ids.push(created["template"]["id"].as_str().unwrap().to_string());

        // The planned DAG is the shared research graph with only research capabilities.
        let planned = created["tasks"].as_array().unwrap();
        let refs: Vec<&str> = planned
            .iter()
            .map(|task| task["ref"].as_str().unwrap())
            .collect();
        assert_eq!(refs, vec!["research", "analyze", "review", "verify"], "{goal}");

        let swarm_id = created["swarmId"].as_str().unwrap().to_string();
        let id_to_ref: std::collections::HashMap<String, String> = planned
            .iter()
            .map(|task| {
                (
                    task["taskId"].as_str().unwrap().to_string(),
                    task["ref"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let tasks = c.request("task.list", json!({ "swarmId": swarm_id })).unwrap();
        let task_rows = tasks["tasks"].as_array().unwrap();
        assert_eq!(task_rows.len(), 4, "{goal}");
        let mut caps_by_ref = std::collections::HashMap::new();
        for task in task_rows {
            let ref_id = id_to_ref[task["taskId"].as_str().unwrap()].as_str();
            let caps: Vec<String> = task["requiredCapabilities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|cap| cap.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                caps_by_ref.insert(ref_id.to_string(), caps),
                None,
                "duplicate ref {ref_id} for {goal}"
            );
        }
        assert_eq!(
            caps_by_ref.get("research").unwrap(),
            &["research".to_string()],
            "{goal}"
        );
        assert_eq!(
            caps_by_ref.get("analyze").unwrap(),
            &["analysis".to_string()],
            "{goal}"
        );
        assert_eq!(
            caps_by_ref.get("review").unwrap(),
            &["review".to_string()],
            "{goal}"
        );
        assert_eq!(
            caps_by_ref.get("verify").unwrap(),
            &["review".to_string()],
            "{goal}"
        );

        let swarm_id = created["swarmId"].as_str().unwrap().to_string();
        let detail = c.request("swarm.get", json!({ "swarmId": swarm_id })).unwrap();
        assert_eq!(detail["swarm"]["integrationBranch"], Value::Null, "{goal}");
        assert_eq!(
            detail["swarm"]["budgetCny"],
            scenario_expectations
                .iter()
                .find(|(id, ..)| *id == expected_id)
                .unwrap()
                .2,
            "{goal}"
        );
        let members = detail["members"].as_array().unwrap();
        assert_eq!(members.len(), 3, "{goal}");
        for member in members {
            for cap in member["capabilities"].as_array().unwrap() {
                assert!(
                    non_code_caps.contains(&cap.as_str().unwrap()),
                    "scenario {expected_id} member {} carries {cap}",
                    member["role"]
                );
            }
        }

        // No Git artifacts, no permission expansion on any generated task.
        for task in task_rows {
            assert_eq!(task["branch"], Value::Null, "{goal}");
            assert_eq!(task["worktreePath"], Value::Null, "{goal}");
            assert_eq!(task["requiredDirs"], json!([]), "{goal}");
            assert_eq!(task["requiredTools"], json!([]), "{goal}");
        }
    }
    selected_ids.sort();
    selected_ids.dedup();
    assert_eq!(selected_ids.len(), scenario_goals.len(), "scenarios must match distinctly");

    // A coding goal still selects the software template (no reverse misclassification).
    let software = c
        .request(
            "swarm.create",
            json!({
                "goal": "fix the checkout bug and refactor the billing module",
                "templateId": "auto",
                "budgetCny": 30,
            }),
        )
        .unwrap();
    assert_eq!(software["template"]["id"], "software-delivery");
    let software_id = software["swarmId"].as_str().unwrap().to_string();
    let software_tasks = c
        .request("task.list", json!({ "swarmId": software_id }))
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

    // Scenario templates export as pure metadata: no permission expansion fields.
    let exported = c
        .request("template.export", json!({ "templateId": "operations" }))
        .unwrap();
    let exported_template = &exported["template"];
    for forbidden in ["allowedDirs", "allowedTools", "requiredDirs", "requiredTools", "grants", "credentials"] {
        assert!(
            exported_template.get(forbidden).is_none(),
            "exported scenario template carries {forbidden}"
        );
    }

    // Importing a scenario template with permission expansion is rejected.
    let mut escalated = exported["template"].clone();
    escalated["id"] = json!("escalated-docs");
    escalated["version"] = json!(1);
    escalated["allowedDirs"] = json!(["/"]);
    let err = c
        .request("template.import", json!({ "template": escalated }))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let mut tool_grant = exported["template"].clone();
    tool_grant["id"] = json!("tool-grant-docs");
    tool_grant["version"] = json!(1);
    tool_grant["requiredTools"] = json!(["shell"]);
    let err = c
        .request("template.import", json!({ "template": tool_grant }))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn scenario_template_versions_shadow_roles_without_mutating_version_one() {
    let t = TestRoot::new("templates-scenario-versions");
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    // A user override of a builtin scenario id at version 2 declares a different
    // (still non-coding) role set; version 1 must stay intact and selectable.
    std::fs::create_dir_all(root_path.join("templates")).unwrap();
    std::fs::write(
        root_path.join("templates").join("documentation-v2.json"),
        r#"{
          "id": "documentation",
          "version": 2,
          "name": "User documentation override",
          "tags": ["documentation"],
          "maxConcurrency": 1,
          "suggestedBudgetCny": 12,
          "autoPlan": true,
          "planStrategy": "research",
          "roles": [
            {"role": "writer", "capabilities": ["research"]},
            {"role": "reviewer", "capabilities": ["review"]}
          ]
        }"#,
    )
    .unwrap();

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    // Creating without a version selects the latest version and its roles.
    let latest = c
        .request(
            "swarm.create",
            json!({
                "goal": "write the operator manual for the billing dashboard",
                "templateId": "documentation",
            }),
        )
        .unwrap();
    assert_eq!(latest["template"]["id"], "documentation");
    assert_eq!(latest["template"]["version"], 2);
    let members = latest["template"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().any(|m| m["role"] == "writer"));
    assert!(members.iter().any(|m| m["role"] == "reviewer"));
    let latest_id = latest["swarmId"].as_str().unwrap().to_string();
    let latest_detail = c
        .request("swarm.get", json!({ "swarmId": latest_id }))
        .unwrap();
    assert_eq!(latest_detail["swarm"]["budgetCny"], 12.0);
    assert_eq!(latest_detail["swarm"]["maxConcurrency"], 1);
    assert_eq!(latest_detail["swarm"]["templateVersion"], 2);
    let planned = latest["tasks"].as_array().unwrap();
    assert_eq!(planned.len(), 4);
    let refs: Vec<&str> = planned
        .iter()
        .map(|task| task["ref"].as_str().unwrap())
        .collect();
    assert_eq!(refs, vec!["research", "analyze", "review", "verify"]);

    // Version 1 stays retrievable with its builtin roles and stays creatable.
    let v1 = c
        .request(
            "template.get",
            json!({ "templateId": "documentation", "version": 1 }),
        )
        .unwrap();
    assert_eq!(v1["template"]["source"], "builtin");
    assert_eq!(v1["template"]["name"], "Documentation team");
    let v1_roles = v1["template"]["roles"].as_array().unwrap();
    assert_eq!(v1_roles.len(), 3);
    assert!(v1_roles.iter().any(|r| r["role"] == "editor"));
    let pinned = c
        .request(
            "swarm.create",
            json!({
                "goal": "write the release notes for the mobile app",
                "templateId": "documentation",
                "templateVersion": 1,
            }),
        )
        .unwrap();
    assert_eq!(pinned["template"]["version"], 1);
    assert_eq!(pinned["template"]["members"].as_array().unwrap().len(), 3);

    // Unknown versions fail clearly instead of silently downgrading roles.
    let missing = c
        .request(
            "swarm.create",
            json!({
                "goal": "write the faq",
                "templateId": "documentation",
                "templateVersion": 99,
            }),
        )
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::Conflict);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn template_metadata_fields_roundtrip_and_reject_invalid_values() {
    let t = TestRoot::new("templates-fields");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let template = json!({
        "id": "review-team",
        "version": 1,
        "roles": [
            {"role": "writer", "capabilities": ["research"]},
            {"role": "reviewer", "capabilities": ["review"]}
        ],
        "preferredModel": "openai/gpt-5",
        "communicationRules": ["cite sources"],
        "qualityGates": ["two independent reviewers agree"],
        "toolRequirements": ["read", "web_search"],
        "skillRequirements": ["tone-review"],
        "rolePrompts": {"writer": "Write a clear briefing.", "reviewer": "Check every claim."},
        "rolePreferredModels": {"reviewer": "anthropic/claude-sonnet"},
        "decompositionStrategy": "research-analyze-review-verify"
    });
    let imported = c
        .request("template.import", json!({ "template": template }))
        .unwrap();
    assert_eq!(imported["imported"], true);
    let exported = c
        .request("template.export", json!({ "templateId": "review-team" }))
        .unwrap();
    let exported_template = &exported["template"];
    assert_eq!(exported_template["preferredModel"], "openai/gpt-5");
    assert_eq!(exported_template["communicationRules"], json!(["cite sources"]));
    assert_eq!(exported_template["qualityGates"], json!(["two independent reviewers agree"]));
    assert_eq!(exported_template["toolRequirements"], json!(["read", "web_search"]));
    assert_eq!(exported_template["skillRequirements"], json!(["tone-review"]));
    assert_eq!(exported_template["rolePrompts"]["writer"], "Write a clear briefing.");
    assert_eq!(exported_template["rolePreferredModels"]["reviewer"], "anthropic/claude-sonnet");
    assert_eq!(exported_template["decompositionStrategy"], "research-analyze-review-verify");

    let mut unknown_role = template.clone();
    unknown_role["id"] = json!("unknown-role");
    unknown_role["rolePrompts"] = json!({"nobody": "ignored prompt"});
    let err = c
        .request("template.import", json!({ "template": unknown_role }))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let mut empty_rule = template.clone();
    empty_rule["id"] = json!("empty-rule");
    empty_rule["communicationRules"] = json!([""]);
    let err = c
        .request("template.import", json!({ "template": empty_rule }))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
