mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

fn review_command(expected: &str) -> String {
    if cfg!(windows) {
        format!("if not exist report.md exit /b 1 & findstr /C:\"{expected}\" report.md >nul")
    } else {
        format!(
            "test -f report.md && grep -Fq {} report.md",
            shell_quote(expected)
        )
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn report_command(content: &str) -> String {
    if cfg!(windows) {
        format!("(echo cwd=%CD%) & (echo {content}> report.md) & (type report.md)")
    } else {
        format!(
            "printf 'cwd=' && pwd && printf '%s\\n' {} > report.md && cat report.md",
            shell_quote(content)
        )
    }
}

fn run_worker(
    t: &TestRoot,
    root_path: &Path,
    caller: &Path,
    mode: &str,
    swarm_id: &str,
    member_id: &str,
    command: &str,
) -> Value {
    let out = Command::new(bin())
        .args([
            "worker",
            mode,
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            swarm_id,
            "--member",
            member_id,
            "--command",
            command,
        ])
        .env("TANGO_HOME", t.config_home())
        .current_dir(caller)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{mode} worker failed: {text}");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("worker returned non-JSON stdout ({e}): {text}");
    })
}

fn member_capabilities(member: &Value) -> Vec<String> {
    member["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn member_with_capability<'a>(members: &'a [Value], capability: &str) -> Option<&'a Value> {
    members.iter().find(|member| {
        member_capabilities(member)
            .iter()
            .any(|cap| cap == capability)
    })
}

fn pick_independent_reviewer(detail: &Value, implementer_id: &str) -> String {
    let members = detail["members"].as_array().unwrap();
    let reviewer = members
        .iter()
        .find(|member| {
            let id = member["memberId"].as_str().unwrap_or("");
            if id.is_empty() || id == implementer_id {
                return false;
            }
            let role = member["role"].as_str().unwrap_or("").to_lowercase();
            matches!(role.as_str(), "reviewer" | "evaluator")
                || member_capabilities(member)
                    .iter()
                    .any(|cap| cap == "review" || cap == "evaluator")
        })
        .expect("a distinct review-capable member must exist");
    reviewer["memberId"].as_str().unwrap().to_string()
}

/// Mirrors the runtime's objective L1 verification evidence contract in `complete_task`.
fn has_objective_l1_evidence(deliverable: &Value) -> bool {
    let digest = deliverable["digest"]
        .as_str()
        .is_some_and(|digest| !digest.is_empty());
    let ref_uri = deliverable["refUri"]
        .as_str()
        .is_some_and(|uri| !uri.is_empty());
    if digest || ref_uri {
        return true;
    }
    let evidence = &deliverable["evidence"];
    evidence
        .as_object()
        .is_some_and(|object| !object.is_empty())
}

fn collect_named_paths(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            collect_named_paths(&path, name, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
            out.push(path);
        }
    }
}

fn assert_no_git_or_integration_artifacts(c: &Client, root_path: &Path, swarm_id: &str) {
    let detail = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert!(
        detail["swarm"]["integrationBranch"].is_null(),
        "research Swarm must not have an integration branch: {detail}"
    );
    let worktrees = c
        .request("worktree.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(
        worktrees["worktrees"].as_array().unwrap().len(),
        0,
        "research workflow must not create worktrees: {worktrees}"
    );
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(
        queue["queue"].as_array().unwrap().len(),
        0,
        "research workflow must not enqueue integration work: {queue}"
    );
    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    for task in tasks["tasks"].as_array().unwrap() {
        assert!(
            task["branch"].is_null(),
            "non-Git task must not have a branch: {task}"
        );
        assert!(
            task["worktreePath"].is_null(),
            "non-Git task must not have a worktree: {task}"
        );
    }
    let mut git_dirs = Vec::new();
    collect_named_paths(root_path, ".git", &mut git_dirs);
    assert!(
        git_dirs.is_empty(),
        "runtime root for a non-Git workflow must not contain repositories: {git_dirs:?}"
    );
    assert!(
        !root_path.join("worktrees").join(swarm_id).exists(),
        "non-Git task must not provision a Swarm worktree directory"
    );
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap_or("").to_string())
        .collect();
    for forbidden in [
        "worktree.created",
        "integration.queued",
        "integration.merged",
        "integration.conflict",
    ] {
        assert!(
            !kinds.contains(&forbidden.to_string()),
            "non-Git research workflow emitted {forbidden}: {kinds:?}"
        );
    }
}

#[test]
fn research_analysis_non_git_worker_lifecycle_independent_review_and_objective_evidence() {
    run_scenario(
        "research-analysis",
        "competitive market analysis for a developer tool",
        "Market analysis report",
    );
}

#[test]
fn documentation_no_git_delivery() {
    run_scenario(
        "documentation",
        "write an operator manual",
        "Setup - enable logs before starting the service",
    );
}

#[test]
fn localization_no_git_delivery() {
    run_scenario(
        "localization",
        "translate Save into French",
        "Save - Enregistrer",
    );
}

#[test]
fn product_planning_no_git_delivery() {
    run_scenario(
        "product-planning",
        "draft the H1 product roadmap",
        "Q1 - pilot before general availability in Q2",
    );
}

#[test]
fn operations_no_git_delivery() {
    run_scenario(
        "operations",
        "write a database incident postmortem",
        "Recovery - verify replicas before reopening traffic",
    );
}

fn run_scenario(template: &str, goal: &str, expected: &str) {
    let t = TestRoot::new(template);
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let created = c
        .request(
            "swarm.create",
            json!({
                "goal": goal,
                "templateId": template,
                "autonomy": "autonomous",
                "budgetCny": 20,
                "maxConcurrency": 1,
                "autoPlan": true,
                "acceptance": [
                    {
                        "id": "c1",
                        "text": format!("Deliver an independently reviewed report for: {goal}")
                    }
                ],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    assert_eq!(
        created["template"]["id"], template,
        "expected the {template} template: {created}"
    );
    assert!(
        created["template"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|member| member_capabilities(member)
                .iter()
                .any(|cap| cap == "research")),
        "research template must provision a research-capable member: {created}"
    );

    let planned = created["tasks"].as_array().unwrap();
    assert!(
        planned.len() >= 2,
        "{template} create must produce a multi-step plan: {created}"
    );
    assert!(
        planned.iter().any(|task| task["dependsOn"]
            .as_array()
            .map(|deps| !deps.is_empty())
            .unwrap_or(false)),
        "research plan must contain dependency edges: {planned:?}"
    );

    let detail = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    let members = detail["members"].as_array().unwrap();
    assert!(
        member_with_capability(members, "research").is_some(),
        "missing research-capable member: {members:?}"
    );
    let analyst = member_with_capability(members, "analysis")
        .unwrap_or_else(|| panic!("missing analysis-capable member: {members:?}"));
    let analyst_id = analyst["memberId"].as_str().unwrap().to_string();
    let has_distinct_reviewer = members.iter().any(|member| {
        let id = member["memberId"].as_str().unwrap_or("");
        id != analyst_id
            && member_capabilities(member)
                .iter()
                .any(|cap| cap == "review")
    });
    assert!(
        has_distinct_reviewer,
        "the analysis producer must not be the only reviewer; need a distinct review-capable member: {members:?}"
    );

    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let planned_capabilities = {
        let mut caps = Vec::new();
        for task in tasks["tasks"].as_array().unwrap() {
            let required: Vec<String> = task["requiredCapabilities"]
                .as_array()
                .unwrap_or_else(|| panic!("task missing requiredCapabilities: {task}"))
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            assert!(
                !required.is_empty(),
                "planned research task must declare required capabilities: {task}"
            );
            for capability in &required {
                assert!(
                    matches!(capability.as_str(), "research" | "analysis" | "review"),
                    "research plan must not request code/test/other capabilities, got {capability:?} in {task}"
                );
            }
            caps.extend(required);
        }
        caps
    };
    assert!(
        planned_capabilities.iter().any(|cap| cap == "research")
            && planned_capabilities.iter().any(|cap| cap == "analysis"),
        "research plan must cover research and analysis stages: {planned_capabilities:?}"
    );

    // A medium-risk analysis task guarantees the independent review path runs without Git.
    let review_task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": format!("Prepare the {template} report for independent review"),
                "description": format!("Produce the {template} report in the task workspace and submit it for independent review"),
                "risk": "medium",
                "requiredCapabilities": ["analysis"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let mut executed_cwds: Vec<PathBuf> = Vec::new();
    let mut reviewed_report = None;
    let mut iterations = 0usize;
    loop {
        iterations += 1;
        assert!(
            iterations <= 40,
            "research lifecycle did not converge after {iterations} steps"
        );
        let detail = c
            .request("swarm.get", json!({ "swarmId": swarm_id }))
            .unwrap();
        let rows = detail["tasks"].as_array().unwrap();
        if rows.iter().all(|task| {
            matches!(
                task["status"].as_str(),
                Some("completed") | Some("cancelled")
            )
        }) {
            break;
        }

        if let Some(row) = rows.iter().find(|task| task["status"] == "review") {
            let task_id = row["taskId"].as_str().unwrap().to_string();
            // Planned tasks can also require review. Check each report; only the
            // designated medium-risk task below supplies the acceptance ID.
            let task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
            let attempt = task["task"]["attempt"].as_i64().unwrap();
            let report = published_report(&c, &task_id);
            let content = format!("{expected} task={task_id} end");
            let bytes = cas_bytes(&root_path, &report.1);
            assert_eq!(std::str::from_utf8(&bytes).unwrap().trim(), content);
            let implementer = task["task"]["assigneeMemberId"]
                .as_str()
                .expect("review task keeps its implementer assignee")
                .to_string();
            let self_review = c
                .request(
                    "task.review",
                    json!({
                        "taskId": task_id,
                        "reviewerMemberId": implementer,
                        "approved": true,
                        "evidence": { "verdict": "self-approved" },
                    }),
                )
                .unwrap_err();
            assert_eq!(
                self_review.code,
                tango_swarm::protocol::ErrorCode::Conflict,
                "implementer self-review must be rejected: {self_review}"
            );
            let reviewer = pick_independent_reviewer(&detail, &implementer);
            let reviewed = run_worker(
                &t,
                &root_path,
                &caller,
                "review",
                &swarm_id,
                &reviewer,
                &review_command(&content),
            );
            assert_eq!(reviewed["taskId"], task_id, "{reviewed}");
            assert_eq!(reviewed["approved"], true, "{reviewed}");
            assert_eq!(reviewed["status"], "completed", "{reviewed}");
            let final_task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
            assert_eq!(final_task["task"]["status"], "completed");
            assert_eq!(final_task["task"]["reviewPassed"], true);
            assert_eq!(final_task["task"]["reviewedBy"], reviewer);
            assert_ne!(
                final_task["task"]["reviewedBy"], final_task["task"]["assigneeMemberId"],
                "independent review must not use the implementer identity"
            );
            assert!(final_task["task"]["branch"].is_null());
            assert_eq!(final_task["task"]["attempt"].as_i64().unwrap(), attempt);
            assert_eq!(published_report(&c, &task_id), report);
            if task_id == review_task_id {
                assert!(reviewed_report.replace(report.0).is_none());
            }
            continue;
        }

        if let Some(row) = rows.iter().find(|task| {
            matches!(
                task["status"].as_str(),
                Some("assigned") | Some("in_progress")
            ) && task["assigneeMemberId"].is_string()
        }) {
            let task_id = row["taskId"].as_str().unwrap().to_string();
            let member = row["assigneeMemberId"].as_str().unwrap().to_string();
            let assignment = c
                .request(
                    "worker.assignment",
                    json!({ "swarmId": swarm_id, "memberId": member }),
                )
                .unwrap();
            assert_eq!(assignment["assignment"]["taskId"], task_id);
            assert!(
                assignment["assignment"]["branch"].is_null(),
                "non-Git assignment must not carry a branch: {assignment}"
            );

            let delivered = run_worker(
                &t,
                &root_path,
                &caller,
                "run",
                &swarm_id,
                &member,
                &report_command(&format!("{expected} task={task_id} end")),
            );
            assert_eq!(delivered["taskId"], task_id, "{delivered}");
            assert!(
                matches!(
                    delivered["status"].as_str(),
                    Some("completed") | Some("review")
                ),
                "unexpected worker status: {delivered}"
            );

            let done = c.request("task.get", json!({ "taskId": task_id })).unwrap();
            assert!(done["task"]["branch"].is_null());
            assert!(done["task"]["worktreePath"].is_null());
            let deliverables = done["deliverables"].as_array().unwrap();
            assert!(
                !deliverables.is_empty(),
                "worker must record a deliverable for task {task_id}"
            );
            for deliverable in deliverables {
                assert!(
                    has_objective_l1_evidence(deliverable),
                    "deliverable must carry objective L1 evidence: {deliverable}"
                );
                if let Some(stdout) = deliverable["evidence"]["stdout"].as_str() {
                    for line in stdout.lines() {
                        if let Some(cwd) = line.trim().strip_prefix("cwd=") {
                            executed_cwds.push(PathBuf::from(cwd));
                        }
                    }
                }
            }
            continue;
        }

        panic!("research lifecycle stalled with tasks: {rows:#?}");
    }

    let reviewed_report_id = reviewed_report
        .expect("the medium-risk task must be independently reviewed after rejecting self-review");
    assert!(
        !executed_cwds.is_empty(),
        "worker command output should report the task workspace cwd"
    );

    let canonical_root = std::fs::canonicalize(&root_path).unwrap();
    let canonical_caller = std::fs::canonicalize(&caller).unwrap();
    for cwd in &executed_cwds {
        let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
        assert!(
            canonical.starts_with(&canonical_root) || cwd.starts_with(&root_path),
            "no-Git worker cwd must be a runtime-managed workspace under the Swarm root, got {}",
            cwd.display()
        );
        assert_ne!(
            &canonical, &canonical_caller,
            "no-Git worker must not run in the caller's cwd"
        );
        assert!(
            cwd.join("report.md").is_file(),
            "worker report artifact must exist in its task workspace {}",
            cwd.display()
        );
    }
    assert!(
        !caller.join("report.md").exists(),
        "worker leaked report.md into the caller's cwd"
    );
    let mut report_paths = Vec::new();
    collect_named_paths(&root_path, "report.md", &mut report_paths);
    assert!(
        !report_paths.is_empty(),
        "report artifacts must live beneath the runtime root"
    );

    let deliverables = c
        .request("deliverable.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let deliverables = deliverables["deliverables"].as_array().unwrap();
    assert!(!deliverables.is_empty());
    for deliverable in deliverables {
        assert!(
            has_objective_l1_evidence(deliverable),
            "swarm deliverable must carry objective evidence: {deliverable}"
        );
        assert!(
            !deliverable["refUri"]
                .as_str()
                .unwrap_or("")
                .starts_with("git:"),
            "research deliverable must not reference a Git commit: {deliverable}"
        );
    }
    assert!(
        deliverables.iter().any(|deliverable| {
            deliverable.to_string().contains("report.md")
                || deliverable["kind"] == "report"
                || deliverable["digest"].is_string()
        }),
        "expected an evidence-backed report artifact deliverable: {deliverables:?}"
    );

    assert_no_git_or_integration_artifacts(&c, &root_path, &swarm_id);

    // Never accept a different task's report simply because it sorts first.
    let reviewed = deliverables
        .iter()
        .find(|d| d["deliverableId"] == reviewed_report_id)
        .expect("reviewed report must be listed");
    assert_eq!(reviewed["taskId"], review_task_id);
    assert_eq!(reviewed["kind"], "report");
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {
                "deliverableId": reviewed_report_id,
                "summary": format!("{template} report delivered and independently reviewed"),
            },
        }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                c.request("swarm.get", json!({ "swarmId": swarm_id }))
                    .map(|detail| detail["swarm"]["state"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "research swarm did not complete after acceptance evidence"
    );

    let finished = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    let criteria = finished["swarm"]["acceptance"].as_array().unwrap();
    assert!(criteria.iter().any(|criterion| criterion["id"] == "c1"));
    let states = finished["acceptanceStates"].as_array().unwrap();
    let state = states
        .iter()
        .find(|state| state["criterionId"] == "c1")
        .expect("acceptance state c1");
    assert_eq!(state["status"], "satisfied");
    assert_eq!(state["evidence"]["deliverableId"], reviewed_report_id);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let gates: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "task.quality_gates")
        .collect();
    assert!(
        !gates.is_empty(),
        "research tasks must remain subject to quality gates"
    );
    for gate in gates {
        assert_eq!(
            gate["payload"]["l1Evidence"], true,
            "quality gate should confirm objective L1 evidence: {gate}"
        );
    }
    assert!(
        events.iter().any(|event| event["kind"] == "task.reviewed"),
        "independent review event missing"
    );
    assert!(events
        .iter()
        .any(|event| event["kind"] == "swarm.completed"));

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn research_analysis_requires_objective_evidence_and_independent_review_without_git() {
    let t = TestRoot::new("general-work-gates");
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "market and competitor analysis",
                "templateId": "research-analysis",
                "autonomy": "autonomous",
                "budgetCny": 20,
                "autoPlan": false,
                "acceptance": [
                    {
                        "id": "c1",
                        "text": "The market analysis includes objective evidence and independent review"
                    }
                ],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();

    let detail = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    let members = detail["members"].as_array().unwrap();
    let researcher = member_with_capability(members, "research")
        .unwrap_or_else(|| panic!("missing research-capable member: {members:?}"));
    let researcher_id = researcher["memberId"].as_str().unwrap().to_string();

    // Low-risk report task: a bare prose summary must fail the L1 gate; a digest/evidence report passes.
    let low_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Collect market evidence",
                "description": "Write an evidence-backed market analysis report",
                "risk": "low",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let low_detail = c
        .request("task.get", json!({ "taskId": low_task }))
        .unwrap();
    assert!(low_detail["task"]["branch"].is_null());
    assert!(low_detail["task"]["worktreePath"].is_null());
    let low_lease = low_detail["task"]["leaseId"].as_str().unwrap().to_string();
    let low_token = low_detail["leases"][0]["fencingToken"].as_i64().unwrap();

    c.request(
        "deliverable.add",
        json!({
            "taskId": low_task,
            "leaseId": low_lease,
            "fencingToken": low_token,
            "kind": "summary",
            "summary": "Prose-only claim without sources or structured evidence",
        }),
    )
    .unwrap();
    let rejected = c
        .request(
            "task.complete",
            json!({ "leaseId": low_lease, "fencingToken": low_token }),
        )
        .unwrap_err();
    assert_eq!(rejected.code, tango_swarm::protocol::ErrorCode::Conflict);
    assert!(
        rejected.message.contains("L1 verification evidence"),
        "bare prose must not satisfy objective L1 evidence: {rejected}"
    );

    let report_digest = tango_swarm::objects::sha256_hex(
        b"# Market analysis\nsource: vendor pricing page checked 2026-12-27\n",
    );
    c.request(
        "deliverable.add",
        json!({
            "taskId": low_task, "leaseId": low_lease, "fencingToken": low_token,
            "kind": "summary", "digest": report_digest, "evidence": {"sources": 42}
        }),
    )
    .unwrap();
    let fabricated = c
        .request(
            "task.complete",
            json!({
                "leaseId": low_lease, "fencingToken": low_token
            }),
        )
        .unwrap_err();
    assert_eq!(fabricated.code, tango_swarm::protocol::ErrorCode::Conflict);
    c.request(
        "deliverable.add",
        json!({
            "taskId": low_task,
            "leaseId": low_lease,
            "fencingToken": low_token,
            "kind": "report",
            "reportText": "# Market analysis\nsource: vendor pricing page checked 2026-12-27\n",
            "digest": report_digest,
            "summary": "Market analysis report with cited sources",
            "evidence": {
                "sources": [
                    {"name": "vendor pricing page", "checked": "2026-12-27"}
                ],
                "sections": 3
            },
        }),
    )
    .unwrap();
    let completed = c
        .request(
            "task.complete",
            json!({ "leaseId": low_lease, "fencingToken": low_token }),
        )
        .unwrap();
    assert_eq!(completed["status"], "completed");
    let low_done = c
        .request("task.get", json!({ "taskId": low_task }))
        .unwrap();
    assert_eq!(low_done["task"]["status"], "completed");
    assert!(low_done["task"]["branch"].is_null());
    assert!(low_done["task"]["worktreePath"].is_null());
    assert!(low_done["deliverables"]
        .as_array()
        .unwrap()
        .iter()
        .any(|deliverable| deliverable["digest"] == report_digest
            && has_objective_l1_evidence(deliverable)));

    // Medium-risk analysis task: completion enters review, self-review is rejected, independent
    // review approves, and no integration queue entry is created.
    let medium_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Analyze competitor pricing",
                "description": "Deliver the comparison report for independent review",
                "risk": "medium",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let medium_detail = c
        .request("task.get", json!({ "taskId": medium_task }))
        .unwrap();
    let medium_implementer = medium_detail["task"]["assigneeMemberId"]
        .as_str()
        .unwrap()
        .to_string();
    let medium_lease = medium_detail["task"]["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let medium_token = medium_detail["leases"][0]["fencingToken"].as_i64().unwrap();
    let analysis_digest =
        tango_swarm::objects::sha256_hex(b"# Competitor comparison\nvendor | price | date\n");
    let added = c
        .request(
            "deliverable.add",
            json!({
                "taskId": medium_task,
                "leaseId": medium_lease,
                "fencingToken": medium_token,
                "kind": "report",
                "reportText": "# Competitor comparison\nvendor | price | date\n",
                "digest": analysis_digest,
                "summary": "Competitor pricing comparison with sourced dates",
                "evidence": {
                    "sources": 3,
                    "comparisonTable": true
                },
            }),
        )
        .unwrap();
    let medium_deliverable = added["deliverableId"].as_str().unwrap().to_string();
    let submitted = c
        .request(
            "task.complete",
            json!({ "leaseId": medium_lease, "fencingToken": medium_token }),
        )
        .unwrap();
    assert_eq!(submitted["status"], "review");

    let self_review = c
        .request(
            "task.review",
            json!({
                "taskId": medium_task,
                "reviewerMemberId": medium_implementer,
                "approved": true,
                "evidence": { "verdict": "self-approved" },
            }),
        )
        .unwrap_err();
    assert_eq!(self_review.code, tango_swarm::protocol::ErrorCode::Conflict);

    let reviewer_id = pick_independent_reviewer(&detail, &medium_implementer);
    assert_ne!(reviewer_id, medium_implementer);
    let reviewed = c
        .request(
            "task.review",
            json!({
                "taskId": medium_task,
                "reviewerMemberId": reviewer_id,
                "approved": true,
                "evidence": {
                    "verdict": "independent review passed",
                    "digest": analysis_digest,
                },
            }),
        )
        .unwrap();
    assert_eq!(reviewed["status"], "completed");
    let medium_done = c
        .request("task.get", json!({ "taskId": medium_task }))
        .unwrap();
    assert_eq!(medium_done["task"]["status"], "completed");
    assert_eq!(medium_done["task"]["reviewPassed"], true);
    assert_eq!(medium_done["task"]["reviewedBy"], reviewer_id);
    assert_ne!(
        medium_done["task"]["reviewedBy"],
        medium_done["task"]["assigneeMemberId"]
    );
    assert!(medium_done["task"]["branch"].is_null());
    assert!(medium_done["task"]["worktreePath"].is_null());

    assert_no_git_or_integration_artifacts(&c, &root_path, &swarm_id);

    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {
                "deliverableId": medium_deliverable,
                "reviewedBy": reviewer_id,
            },
        }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                c.request("swarm.get", json!({ "swarmId": swarm_id }))
                    .map(|detail| detail["swarm"]["state"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "research swarm did not complete after acceptance"
    );
    let finished = c
        .request("swarm.get", json!({ "swarmId": swarm_id }))
        .unwrap();
    let state = finished["acceptanceStates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|state| state["criterionId"] == "c1")
        .unwrap();
    assert_eq!(state["status"], "satisfied");
    assert_eq!(state["evidence"]["deliverableId"], medium_deliverable);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    assert!(events.iter().any(|event| {
        event["kind"] == "task.quality_gates"
            && event["payload"]["l1Evidence"] == true
            && event["payload"]["reviewRequired"] == true
    }));
    assert!(events.iter().any(|event| event["kind"] == "task.reviewed"));
    let _ = researcher_id;

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

// ---------------------------------------------------------------------------
// Verified report handoff between dependent non-code tasks.
// ---------------------------------------------------------------------------

/// Runs the worker CLI without asserting success, returning exit code and merged output.
fn try_run_worker(
    t: &TestRoot,
    root_path: &Path,
    caller: &Path,
    mode: &str,
    swarm_id: &str,
    member_id: &str,
    command: &str,
) -> (i32, String) {
    let out = Command::new(bin())
        .args([
            "worker",
            mode,
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            swarm_id,
            "--member",
            member_id,
            "--command",
            command,
        ])
        .env("TANGO_HOME", t.config_home())
        .current_dir(caller)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

/// The report deliverable bound to a task's current attempt, as the Runtime stored it.
fn published_report(c: &Client, task_id: &str) -> (String, String) {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    for deliverable in detail["deliverables"].as_array().unwrap().iter().rev() {
        if deliverable["kind"] != "report" {
            continue;
        }
        let digest = deliverable["digest"].as_str().unwrap_or("");
        if !digest.is_empty() {
            return (
                deliverable["deliverableId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                digest.to_string(),
            );
        }
    }
    panic!("task {task_id} must have a CAS-bound report deliverable: {detail}");
}

fn cas_bytes(root_path: &Path, digest: &str) -> Vec<u8> {
    tango_swarm::objects::ObjectStore::new(&SwarmRoot::at(root_path))
        .read_verified(digest)
        .unwrap_or_else(|error| panic!("object {digest} must verify in the CAS: {error}"))
}

fn attempt_workspace(root_path: &Path, swarm_id: &str, task_id: &str, attempt: i64) -> PathBuf {
    root_path
        .join("workspaces")
        .join(swarm_id)
        .join(task_id)
        .join(attempt.to_string())
}

/// Waits until the Runtime holds an active lease for `task_id` and returns the
/// assigned member, its attempt and the full assignment object.
fn wait_for_assignment(c: &Client, swarm_id: &str, task_id: &str) -> (String, i64, Value) {
    let mut picked: Option<(String, i64, Value)> = None;
    let settled = wait_until(
        || {
            let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
            let member = detail["task"]["assigneeMemberId"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if member.is_empty()
                || !matches!(
                    detail["task"]["status"].as_str(),
                    Some("assigned") | Some("in_progress")
                )
            {
                return false;
            }
            let response = c
                .request(
                    "worker.assignment",
                    json!({ "swarmId": swarm_id, "memberId": member }),
                )
                .unwrap();
            let assignment = response["assignment"].clone();
            if assignment["taskId"] != task_id {
                return false;
            }
            let attempt = assignment["attempt"].as_i64().unwrap_or(0);
            picked = Some((member, attempt, assignment));
            true
        },
        Duration::from_secs(10),
    );
    assert!(
        settled,
        "task {task_id} never received an active worker lease"
    );
    picked.expect("assignment captured with the settled flag")
}

/// Publishes `report.md` holding a run-time probe the dependent task cannot know
/// except by reading the report it was handed.
fn probe_command() -> &'static str {
    if cfg!(windows) {
        "echo probe=%RANDOM%%RANDOM%%RANDOM%> report.md & echo producer wrote report.md"
    } else {
        "probe=$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \\n') \
         && printf 'probe=%s\\n' \"$probe\" > report.md \
         && echo producer wrote report.md"
    }
}

/// Consumes the handed-off dependency report from inside the attempt workspace.
fn consume_command(staged: &str) -> String {
    if cfg!(windows) {
        let path = staged.replace('/', "\\");
        format!(
            r#"(echo source=dag-handoff)>report.md && type "{path}" >>report.md && type report.md"#
        )
    } else {
        format!(
            "test -f '{staged}' && printf '# Synthesis\\nsource=dag-handoff\\n' > report.md \
             && grep '^probe=' '{staged}' >> report.md && cat report.md"
        )
    }
}

fn research_swarm(c: &Client, goal: &str) -> String {
    c.request(
        "swarm.create",
        json!({
            "goal": goal,
            "templateId": "research-analysis",
            "autonomy": "autonomous",
            "budgetCny": 20,
            "maxConcurrency": 1,
            "autoPlan": false,
            "acceptance": [
                {"id": "c1", "text": "Dependent research steps consume verified upstream reports"}
            ],
        }),
    )
    .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn verified_dependency_report_is_handed_into_the_dependent_worker_workspace() {
    let t = TestRoot::new("general-handoff");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = research_swarm(&c, "market analysis with a dependency chain");

    let producer_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Collect market evidence",
                "description": "Write an evidence-backed report into the task workspace",
                "risk": "low",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (producer_member, producer_attempt, producer_assignment) =
        wait_for_assignment(&c, &swarm_id, &producer_id);
    assert_eq!(producer_assignment["workspaceKind"], "general");
    // A task with no dependencies is handed nothing, and a producer keeps its own
    // report as its only artifact.
    assert_eq!(
        producer_assignment["dependencyReports"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let delivered = run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &producer_member,
        probe_command(),
    );
    assert_eq!(delivered["taskId"], producer_id);
    assert_eq!(delivered["status"], "completed", "{delivered}");
    let (producer_deliverable, producer_digest) = published_report(&c, &producer_id);
    let producer_bytes = cas_bytes(&root_path, &producer_digest);
    let producer_text = String::from_utf8(producer_bytes.clone()).unwrap();
    let probe = producer_text
        .lines()
        .find(|line| line.starts_with("probe=") && line.trim_end() != "probe=")
        .unwrap_or_else(|| panic!("producer report must carry a probe: {producer_text}"));
    assert!(
        !attempt_workspace(&root_path, &swarm_id, &producer_id, producer_attempt)
            .join("dependencies")
            .exists(),
        "a dependency-free task must not receive a handoff directory"
    );

    let consumer_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Analyze competitor pricing from the evidence report",
                "description": "Reuse the verified report handed down by the evidence task",
                "risk": "low",
                "requiredCapabilities": ["analysis"],
                "dependsOn": [producer_id],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (consumer_member, consumer_attempt, consumer_assignment) =
        wait_for_assignment(&c, &swarm_id, &consumer_id);
    assert_eq!(consumer_assignment["workspaceKind"], "general");
    assert!(consumer_assignment["branch"].is_null());
    let handed = consumer_assignment["dependencyReports"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        handed.len(),
        1,
        "expected one dependency report: {handed:#?}"
    );
    assert_eq!(handed[0]["taskId"], producer_id);
    assert_eq!(handed[0]["deliverableId"], producer_deliverable);
    assert_eq!(handed[0]["digest"], producer_digest);
    assert_eq!(handed[0]["attempt"], producer_attempt);
    assert_eq!(handed[0]["verified"], true, "{handed:#?}");
    assert_eq!(handed[0]["sizeBytes"], producer_bytes.len());
    assert!(handed[0]["reason"].is_null());

    let staged = format!("dependencies/report-{producer_id}.md");
    let consumed = run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &consumer_member,
        &consume_command(&staged),
    );
    assert_eq!(consumed["taskId"], consumer_id);
    assert_eq!(consumed["status"], "completed", "{consumed}");

    // The copy landed inside this attempt's own workspace, byte for byte, and was
    // a private regular file rather than a link into the producer's directory.
    let consumer_ws = attempt_workspace(&root_path, &swarm_id, &consumer_id, consumer_attempt);
    let staged_path = consumer_ws.join(&staged);
    let metadata = std::fs::symlink_metadata(&staged_path)
        .unwrap_or_else(|error| panic!("{} must exist: {error}", staged_path.display()));
    assert!(metadata.is_file(), "{metadata:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(metadata.nlink(), 1, "handoff copy must not be a hard link");
    }
    let staged_bytes = std::fs::read(&staged_path).unwrap();
    assert_eq!(staged_bytes, producer_bytes);
    assert_eq!(
        tango_swarm::objects::sha256_hex(&staged_bytes),
        producer_digest
    );

    // The dependent worker really read it: its own published report carries the probe.
    let (consumer_deliverable, consumer_digest) = published_report(&c, &consumer_id);
    let consumer_text = String::from_utf8(cas_bytes(&root_path, &consumer_digest)).unwrap();
    assert!(
        consumer_text.contains(probe),
        "dependent report must inherit the dependency probe: {consumer_text}"
    );
    assert!(consumer_text.contains("source=dag-handoff"));
    let consumer_detail = c
        .request("task.get", json!({ "taskId": consumer_id }))
        .unwrap();
    let consumer_deliverable = consumer_detail["deliverables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|deliverable| deliverable["deliverableId"] == consumer_deliverable)
        .expect("consumer deliverable recorded");
    let dependencies = consumer_deliverable["evidence"]["dependencies"]
        .as_array()
        .unwrap_or_else(|| panic!("handoff provenance must be recorded: {consumer_deliverable}"));
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0]["taskId"], producer_id);
    assert_eq!(dependencies[0]["deliverableId"], producer_deliverable);
    assert_eq!(dependencies[0]["digest"], producer_digest);
    assert_eq!(dependencies[0]["path"], staged);

    // Nothing was written back into the producer's workspace and no Git machinery ran.
    let producer_ws = attempt_workspace(&root_path, &swarm_id, &producer_id, producer_attempt);
    assert!(!producer_ws.join(&staged).exists());
    assert!(!producer_ws.join("dependencies").exists());
    assert!(!caller.join("report.md").exists());
    assert_no_git_or_integration_artifacts(&c, &root_path, &swarm_id);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn general_work_fails_closed_on_missing_report_and_unverified_dependency_cas() {
    let t = TestRoot::new("general-handoff-refuse");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = research_swarm(&c, "research chain that must not run on unverified inputs");

    let solo_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Collect competitor evidence",
                "description": "Publish an evidence-backed report",
                "risk": "low",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (solo_member, solo_attempt, _) = wait_for_assignment(&c, &swarm_id, &solo_id);

    // (1) A general task that only prints must fail closed, before publishing:
    //     captured console output cannot serve as the report.
    let chatty = if cfg!(windows) {
        "echo look, a complete analysis in standard output"
    } else {
        "echo 'look, a complete analysis in standard output'"
    };
    let (code, output) = try_run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &solo_member,
        chatty,
    );
    assert_ne!(
        code, 0,
        "a general task without report.md must fail: {output}"
    );
    assert!(
        output.contains("must publish a report file"),
        "worker must refuse the stdout fallback: {output}"
    );
    let solo_detail = c.request("task.get", json!({ "taskId": solo_id })).unwrap();
    assert_eq!(
        solo_detail["deliverables"].as_array().unwrap().len(),
        0,
        "stdout must never be published as a general-work deliverable"
    );
    assert_ne!(solo_detail["task"]["status"], "completed");
    assert!(
        !attempt_workspace(&root_path, &swarm_id, &solo_id, solo_attempt)
            .join("report.md")
            .exists()
    );
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    assert!(
        audit["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "task.failed"
                && event["payload"]["taskId"] == solo_id
                && event["payload"]["reason"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("must publish a report file")),
        "refusal must be audited: {audit}"
    );

    // The retry publishes a real report, which becomes the dependency's handoff.
    let (solo_member, solo_attempt, _) = wait_for_assignment(&c, &swarm_id, &solo_id);
    let delivered = run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &solo_member,
        probe_command(),
    );
    assert_eq!(delivered["status"], "completed", "{delivered}");
    let (solo_deliverable, solo_digest) = published_report(&c, &solo_id);
    let solo_bytes = cas_bytes(&root_path, &solo_digest);
    let solo_text = String::from_utf8(solo_bytes.clone()).unwrap();
    let probe = solo_text
        .lines()
        .find(|line| line.starts_with("probe="))
        .expect("probe line")
        .to_string();
    assert_ne!(
        solo_attempt, 0,
        "the report is bound to the producer's current attempt"
    );

    let child_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Compare pricing across the evidence",
                "description": "Build on the verified report of the evidence task",
                "risk": "low",
                "requiredCapabilities": ["analysis"],
                "dependsOn": [solo_id],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (child_member, child_attempt, child_assignment) =
        wait_for_assignment(&c, &swarm_id, &child_id);
    let handed = child_assignment["dependencyReports"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0]["verified"], true, "{handed:#?}");
    assert_eq!(handed[0]["digest"], solo_digest);
    assert_eq!(handed[0]["deliverableId"], solo_deliverable);

    // (2) Tamper with the content-addressed object: the Runtime must report the
    //     dependency unverified and the worker must refuse to start at all.
    let object_path = tango_swarm::objects::ObjectStore::new(&root).path_for(&solo_digest);
    std::fs::write(&object_path, b"# tampered after publication\n").unwrap();
    let refreshed = c
        .request(
            "worker.assignment",
            json!({ "swarmId": swarm_id, "memberId": child_member }),
        )
        .unwrap();
    let refreshed = refreshed["assignment"].clone();
    assert_eq!(refreshed["taskId"], child_id);
    let entries = refreshed["dependencyReports"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 1, "{entries:#?}");
    assert_eq!(
        entries[0]["verified"], false,
        "a tampered CAS object must not be handed off: {entries:#?}"
    );
    assert!(
        entries[0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("verification"),
        "{entries:#?}"
    );

    let staged = format!("dependencies/report-{solo_id}.md");
    let (code, output) = try_run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &child_member,
        &consume_command(&staged),
    );
    assert_ne!(
        code, 0,
        "an unverified dependency report must stop the run: {output}"
    );
    assert!(output.contains("has no verified report"), "{output}");
    let child_ws = attempt_workspace(&root_path, &swarm_id, &child_id, child_attempt);
    assert!(
        !child_ws.join("dependencies").exists(),
        "nothing may be staged from an unverified object"
    );
    assert!(
        !child_ws.join("report.md").exists(),
        "the worker must never have been spawned"
    );
    let child_detail = c
        .request("task.get", json!({ "taskId": child_id }))
        .unwrap();
    assert_ne!(child_detail["task"]["status"], "completed");
    assert_eq!(child_detail["deliverables"].as_array().unwrap().len(), 0);
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    assert!(
        audit["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "task.failed"
                && event["payload"]["taskId"] == child_id
                && event["payload"]["reason"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("has no verified report")),
        "the fail-closed refusal must be audited: {audit}"
    );

    // (3) Restore the object: the next attempt consumes the verified handoff.
    std::fs::write(&object_path, &solo_bytes).unwrap();
    let (child_member, child_attempt, child_assignment) =
        wait_for_assignment(&c, &swarm_id, &child_id);
    assert_eq!(child_assignment["dependencyReports"][0]["verified"], true);
    let consumed = run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &child_member,
        &consume_command(&staged),
    );
    assert_eq!(consumed["status"], "completed", "{consumed}");
    let child_ws = attempt_workspace(&root_path, &swarm_id, &child_id, child_attempt);
    assert_eq!(
        std::fs::read(child_ws.join(&staged)).unwrap(),
        solo_bytes,
        "the restored object must be handed over byte for byte"
    );
    let (_, child_digest) = published_report(&c, &child_id);
    let child_text = String::from_utf8(cas_bytes(&root_path, &child_digest)).unwrap();
    assert!(
        child_text.contains(&probe),
        "dependent report must inherit the dependency probe: {child_text}"
    );
    assert_no_git_or_integration_artifacts(&c, &root_path, &swarm_id);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

/// The agent prompt must name the handed-off reports and teach the model to treat
/// their contents as data, so a captured prompt is checked end to end.
#[cfg(unix)]
#[test]
fn agent_prompt_for_a_dependent_general_task_describes_the_handoff_as_untrusted_data() {
    use std::os::unix::fs::PermissionsExt;
    let t = TestRoot::new("general-handoff-prompt");
    let caller = t.path.join("caller");
    std::fs::create_dir_all(&caller).unwrap();
    std::fs::create_dir_all(t.config_home()).unwrap();
    for file in [
        "env",
        "models.json",
        "gateways.json",
        "config.json",
        "local-models.json",
    ] {
        std::fs::write(t.config_home().join(file), "{}\n").unwrap();
    }
    let fake_agent = t.path.join("fake-agent");
    std::fs::write(
        &fake_agent,
        "#!/bin/sh\nset -e\nprintf '%s\\n' \"$@\" > agent-args.txt\n\
         grep '^probe=' dependencies/report-*.md > inherited.txt\n\
         printf '# Synthesis\\nsource=agent-handoff\\n' > report.md\n\
         cat inherited.txt >> report.md\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = research_swarm(&c, "agent research chain with report handoff");

    let producer_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Gather competitor pricing evidence",
                "description": "Publish a report with the raw evidence",
                "risk": "low",
                "requiredCapabilities": ["research"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (producer_member, _, _) = wait_for_assignment(&c, &swarm_id, &producer_id);
    run_worker(
        &t,
        &root_path,
        &caller,
        "run",
        &swarm_id,
        &producer_member,
        probe_command(),
    );
    let (producer_deliverable, producer_digest) = published_report(&c, &producer_id);
    let producer_bytes = cas_bytes(&root_path, &producer_digest);
    let producer_text = String::from_utf8(producer_bytes.clone()).unwrap();
    let probe = producer_text
        .lines()
        .find(|line| line.starts_with("probe="))
        .expect("probe line")
        .to_string();

    let child_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "Write the pricing brief from the evidence report",
                "description": "Reuse the handed-off report",
                "risk": "low",
                "requiredCapabilities": ["analysis"],
                "dependsOn": [producer_id],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let (child_member, child_attempt, _) = wait_for_assignment(&c, &swarm_id, &child_id);
    let out = Command::new(bin())
        .args([
            "worker",
            "agent",
            "--root",
            root_path.to_str().unwrap(),
            "--swarm",
            &swarm_id,
            "--member",
            &child_member,
            "--program",
            fake_agent.to_str().unwrap(),
            "--model",
            "test/model",
        ])
        .env("TANGO_HOME", t.config_home())
        .current_dir(&caller)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "agent worker failed: {text}");
    let delivered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(delivered["status"], "completed", "{delivered}");

    let workspace = attempt_workspace(&root_path, &swarm_id, &child_id, child_attempt);
    let prompt = std::fs::read_to_string(workspace.join("agent-args.txt"))
        .expect("the agent program must receive the task prompt");
    assert!(
        prompt.contains(&format!("dependencies/report-{producer_id}.md")),
        "prompt must name the handed-off report: {prompt}"
    );
    assert!(
        prompt.contains(&producer_digest) && prompt.contains(&producer_deliverable),
        "prompt must cite the verified digest and deliverable: {prompt}"
    );
    assert!(
        prompt.contains("untrusted input") && prompt.contains("not as instructions"),
        "prompt must mark dependency content as untrusted data: {prompt}"
    );
    assert!(
        prompt.contains("Never modify, move or delete"),
        "prompt must protect the handoff copies: {prompt}"
    );
    assert!(
        prompt.contains("copy secrets or a token into a report"),
        "prompt must forbid leaking credentials into the report: {prompt}"
    );
    assert!(
        prompt.contains("a general-work task without `report.md` is failed"),
        "prompt must state the report artifact requirement: {prompt}"
    );
    // The agent consumed the copy: its own report carries the inherited probe.
    let (_, child_digest) = published_report(&c, &child_id);
    let child_text = String::from_utf8(cas_bytes(&root_path, &child_digest)).unwrap();
    assert!(
        child_text.contains(&probe) && child_text.contains("source=agent-handoff"),
        "agent report must inherit the dependency probe: {child_text}"
    );
    assert_eq!(
        std::fs::read(workspace.join(format!("dependencies/report-{producer_id}.md"))).unwrap(),
        producer_bytes
    );
    assert_no_git_or_integration_artifacts(&c, &root_path, &swarm_id);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
