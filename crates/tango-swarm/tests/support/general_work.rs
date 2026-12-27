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

fn worker_command() -> &'static str {
    if cfg!(windows) {
        "(echo cwd=%CD%) & (echo # Market analysis report> report.md) & (echo artifact=report.md>> report.md) & (type report.md)"
    } else {
        "printf 'cwd=' && pwd && printf '# Market analysis report\\nartifact=report.md\\nverified evidence\\n' > report.md && cat report.md"
    }
}

fn review_command() -> &'static str {
    if cfg!(windows) {
        "if not exist report.md exit /b 1 & findstr /C:\"artifact=report.md\" report.md >nul"
    } else {
        "test -f report.md && grep -q 'artifact=report.md' report.md"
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
    let t = TestRoot::new("general-work-e2e");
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
                "goal": "competitive market analysis for a developer tool",
                "templateId": "research-analysis",
                "autonomy": "autonomous",
                "budgetCny": 20,
                "maxConcurrency": 1,
                "autoPlan": true,
                "acceptance": [
                    {
                        "id": "c1",
                        "text": "Evidence-backed research report is delivered and independently reviewed"
                    }
                ],
            }),
        )
        .unwrap();
    let swarm_id = created["swarmId"].as_str().unwrap().to_string();
    assert_eq!(
        created["template"]["id"], "research-analysis",
        "expected the research template: {created}"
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
        "research-analysis create must produce a multi-step plan: {created}"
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
                "title": "Independently review market analysis findings",
                "description": "Produce an evidence-backed report in the task workspace and submit it for independent review",
                "risk": "medium",
                "requiredCapabilities": ["analysis"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let mut executed_cwds: Vec<PathBuf> = Vec::new();
    let mut saw_self_review_blocked = false;
    let mut saw_independent_review = false;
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
            let task = c.request("task.get", json!({ "taskId": task_id })).unwrap();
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
            saw_self_review_blocked = true;

            let reviewer = pick_independent_reviewer(&detail, &implementer);
            let reviewed = run_worker(
                &t,
                &root_path,
                &caller,
                "review",
                &swarm_id,
                &reviewer,
                review_command(),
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
            saw_independent_review = true;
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
                worker_command(),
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

    assert!(
        saw_self_review_blocked,
        "self-review path was never exercised"
    );
    assert!(
        saw_independent_review,
        "independent review of the medium-risk task never ran"
    );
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

    // Bind acceptance evidence to a current deliverable and complete the Swarm.
    let latest_deliverable = &deliverables[0];
    let latest_deliverable_id = latest_deliverable["deliverableId"].as_str().unwrap();
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {
                "deliverableId": latest_deliverable_id,
                "summary": "Research report delivered, independently reviewed, no Git artifacts required",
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
    assert_eq!(state["evidence"]["deliverableId"], latest_deliverable_id);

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
    let _ = review_task_id;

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
    c.request("deliverable.add", json!({
        "taskId": low_task, "leaseId": low_lease, "fencingToken": low_token,
        "kind": "summary", "digest": report_digest, "evidence": {"sources": 42}
    })).unwrap();
    let fabricated = c.request("task.complete", json!({
        "leaseId": low_lease, "fencingToken": low_token
    })).unwrap_err();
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
