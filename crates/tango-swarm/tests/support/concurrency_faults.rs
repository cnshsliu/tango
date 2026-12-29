mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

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

fn active_lease(detail: &Value) -> (String, i64) {
    let lease = detail["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lease| lease["status"] == "active")
        .expect("active lease");
    (
        lease["leaseId"].as_str().unwrap().to_string(),
        lease["fencingToken"].as_i64().unwrap(),
    )
}

fn commit_file(worktree: &Path, name: &str, content: &str) {
    std::fs::write(worktree.join(name), content).unwrap();
    git(worktree, &["add", name]);
    git(worktree, &["commit", "-m", "deliver"]);
}

#[test]
fn parallel_task_fault_is_leased_retried_and_fenced_while_sibling_delivers() {
    let t = TestRoot::new("concurrency-fault");
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-m", "initial"]);

    let root_path = t.path.join("runtime");
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "two parallel tasks, one worker crashes",
                "autonomy": "autonomous",
                "budgetCny": 60,
                "maxConcurrency": 2,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let plan = c
        .request(
            "swarm.plan",
            json!({
                "swarmId": swarm_id,
                "tasks": [
                    {"ref": "a", "title": "alpha", "risk": "medium", "requiredCapabilities": ["code"]},
                    {"ref": "b", "title": "beta", "risk": "medium", "requiredCapabilities": ["code"]}
                ]
            }),
        )
        .unwrap();
    let task_a = plan["tasks"][0]["taskId"].as_str().unwrap().to_string();
    let task_b = plan["tasks"][1]["taskId"].as_str().unwrap().to_string();

    let add_member = |role: &str, name: &str, caps: Value| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": role, "name": name, "capabilities": caps }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let _impl_a = add_member("implementer", "impl-a", json!(["code"]));
    let _impl_b = add_member("implementer", "impl-b", json!(["code"]));
    let reviewer = add_member("reviewer", "reviewer", json!(["review"]));

    let worktree_a = c
        .request("worktree.create", json!({ "taskId": task_a }))
        .unwrap();
    let worktree_a_path = root_path.join(worktree_a["worktreePath"].as_str().unwrap());
    let worktree_b = c
        .request("worktree.create", json!({ "taskId": task_b }))
        .unwrap();
    let worktree_b_path = root_path.join(worktree_b["worktreePath"].as_str().unwrap());

    let detail_a = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    let (old_lease, old_token) = active_lease(&detail_a);
    assert!(detail_a["task"]["assigneeMemberId"].is_string());
    c.request(
        "task.progress",
        json!({
            "leaseId": old_lease,
            "fencingToken": old_token,
            "stage": "started",
            "message": "worker a started before crash",
        }),
    )
    .unwrap();

    // Worker A stalls without heartbeat: shorten the lease so the maintenance sweeper expires it.
    c.request(
        "lease.renew",
        json!({ "leaseId": old_lease, "fencingToken": old_token, "ttlMs": 1 }),
    )
    .unwrap();

    // Meanwhile worker B completes its task and submits the deliverable for review.
    let detail_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    let (lease_b, token_b) = active_lease(&detail_b);
    assert!(detail_b["task"]["assigneeMemberId"].is_string());
    commit_file(&worktree_b_path, "beta.txt", "beta-v1\n");
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_b,
            "leaseId": lease_b,
            "fencingToken": token_b,
            "kind": "commit",
            "summary": "beta delivered while sibling lease expires",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    let completed_b = c
        .request(
            "task.complete",
            json!({ "leaseId": lease_b, "fencingToken": token_b }),
        )
        .unwrap();
    assert_eq!(completed_b["status"], "review");

    // Task A is recovered onto a fresh attempt/fencing token by the sweeper.
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": task_a }))
                    .map(|d| {
                        d["leases"].as_array().map(|ls| {
                            ls.iter().any(|l| l["status"] == "expired")
                                && ls
                                    .iter()
                                    .any(|l| l["status"] == "active" && l["leaseId"] != old_lease.as_str())
                        }).unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "expired lease was not replaced by a fenced retry"
    );
    let detail_a2 = c.request("task.get", json!({ "taskId": task_a })).unwrap();
    let (new_lease, new_token) = active_lease(&detail_a2);
    assert_ne!(new_lease, old_lease);
    assert!(new_token > old_token);
    assert!(detail_a2["task"]["assigneeMemberId"].is_string());
    assert!(detail_a2["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|attempt| attempt["result"] == "lease_expired"));

    // The crashed/old holder is fenced out of both progress and completion.
    let stale_progress = c
        .request(
            "task.progress",
            json!({
                "leaseId": old_lease,
                "fencingToken": old_token,
                "stage": "progress",
                "message": "stale write",
            }),
        )
        .unwrap_err();
    assert_eq!(stale_progress.code, tango_swarm::protocol::ErrorCode::Conflict);
    let stale_complete = c
        .request(
            "task.complete",
            json!({ "leaseId": old_lease, "fencingToken": old_token }),
        )
        .unwrap_err();
    assert_eq!(stale_complete.code, tango_swarm::protocol::ErrorCode::Conflict);

    // Review B while A's fresh attempt delivers.
    let reviewed_b = c
        .request(
            "task.review",
            json!({
                "taskId": task_b,
                "reviewerMemberId": reviewer,
                "approved": true,
                "evidence": { "checked": "beta" },
            }),
        )
        .unwrap();
    assert_eq!(reviewed_b["status"], "completed");

    commit_file(&worktree_a_path, "alpha.txt", "alpha-v1\n");
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_a,
            "leaseId": new_lease,
            "fencingToken": new_token,
            "kind": "commit",
            "summary": "alpha delivered after lease recovery",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    let completed_a = c
        .request(
            "task.complete",
            json!({ "leaseId": new_lease, "fencingToken": new_token }),
        )
        .unwrap();
    assert_eq!(completed_a["status"], "review");
    c.request(
        "task.review",
        json!({
            "taskId": task_a,
            "reviewerMemberId": reviewer,
            "approved": true,
            "evidence": { "checked": "alpha" },
        }),
    )
    .unwrap();

    assert!(
        wait_until(
            || {
                c.request("integration.list", json!({ "swarmId": swarm_id }))
                    .map(|v| {
                        v["queue"].as_array().map(|q| {
                            q.len() == 2 && q.iter().all(|row| row["status"] == "merged")
                        }).unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "both concurrently delivered branches were not auto-integrated"
    );
    let branch = format!("swarm/{swarm_id}/integration");
    assert_eq!(git(&repo, &["show", &format!("{branch}:alpha.txt")]), "alpha-v1");
    assert_eq!(git(&repo, &["show", &format!("{branch}:beta.txt")]), "beta-v1");
    assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "base\n");
    assert!(!repo.join("alpha.txt").exists());

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "lease.expired",
        "task.reviewed",
        "integration.queued",
        "integration.merged",
        "swarm.planned",
    ] {
        assert!(kinds.contains(&expected.to_string()), "missing {expected}: {kinds:?}");
    }

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn concurrent_task_creation_grants_at_most_one_active_lease_under_concurrency_limit() {
    let t = TestRoot::new("concurrent-claim");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({"goal": "concurrent claims", "autonomy": "autonomous", "budgetCny": 20,
                   "maxConcurrency": 1}),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    for name in ["worker-a", "worker-b"] {
        c.request(
            "member.add",
            json!({"swarmId": swarm_id, "role": "implementer", "name": name, "capabilities": ["code"]}),
        )
        .unwrap();
    }
    let mut handles = Vec::new();
    for index in 0..4 {
        let root = root.clone();
        let swarm_id = swarm_id.clone();
        handles.push(std::thread::spawn(move || {
            let client = Client::connect_local(&root).unwrap();
            client
                .request(
                    "task.create",
                    json!({"swarmId": swarm_id, "title": format!("competing task {index}"),
                           "risk": "low", "requiredCapabilities": ["code"]}),
                )
                .unwrap()["taskId"]
                .as_str()
                .unwrap()
                .to_string()
        }));
    }
    let ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let mut assigned = 0;
    let mut active_leases = 0;
    for id in &ids {
        let detail = c.request("task.get", json!({"taskId": id})).unwrap();
        let leases = detail["leases"].as_array().unwrap();
        let active: Vec<_> = leases.iter().filter(|l| l["status"] == "active").collect();
        assert!(active.len() <= 1, "task has multiple active leases: {leases:?}");
        active_leases += active.len();
        if let Some(lease) = active.first() {
            assigned += 1;
            assert_eq!(detail["task"]["assigneeMemberId"], lease["memberId"]);
        }
    }
    assert_eq!(assigned, 1, "only one task may run under maxConcurrency=1");
    assert_eq!(active_leases, 1);
    stop(srv, c);
}

fn stop(srv: RunningServer, client: Client) {
    let _ = client.request("runtime.shutdown", json!({"graceMs": 500}));
    let _ = srv.wait();
}
