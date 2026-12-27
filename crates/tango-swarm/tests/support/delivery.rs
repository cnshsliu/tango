mod common;
use common::TestRoot;
use serde_json::json;
use std::path::Path;
use std::process::Command;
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

fn init_repo(t: &TestRoot) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "base\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    let root = t.path.join("runtime");
    (repo, root)
}

fn start_swarm(
    c: &Client,
    repo: &Path,
    max_concurrency: i64,
) -> String {
    c.request(
        "swarm.create",
        json!({
            "goal": "deliver code",
            "autonomy": "autonomous",
            "budgetCny": 100,
            "maxConcurrency": max_concurrency,
            "projectRoot": repo.display().to_string(),
            "baseRef": "main",
        }),
    )
    .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn worktree_task_is_integrated_to_swarm_branch_without_touching_main() {
    let t = TestRoot::new("delivery-merge");
    let (repo, root_path) = init_repo(&t);
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = start_swarm(&c, &repo, 1);
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "dev",
                "capabilities": ["code"],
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
                "title": "update file",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt = c
        .request("worktree.create", json!({ "taskId": task_id }))
        .unwrap();
    let branch = wt["branch"].as_str().unwrap().to_string();
    let worktree = wt["absolutePath"].as_str().unwrap().to_string();
    assert!(Path::new(&worktree).is_dir());
    assert_eq!(wt["worktreePath"], format!("worktrees/{swarm_id}/{task_id}"));

    // Worker edits and commits in its isolated worktree.
    std::fs::write(Path::new(&worktree).join("file.txt"), "feature\n").unwrap();
    git(Path::new(&worktree), &["add", "file.txt"]);
    git(Path::new(&worktree), &["commit", "-m", "implement feature"]);

    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    assert_eq!(detail["task"]["status"], "assigned");
    let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
    let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
    c.request(
        "deliverable.add",
        json!({
            "taskId": task_id,
            "leaseId": lease_id,
            "fencingToken": token,
            "kind": "commit",
            "refUri": branch,
            "summary": "feature commit",
            "evidence": {"selfCheck": "ok"},
        }),
    )
    .unwrap();
    let completed = c
        .request(
            "task.complete",
            json!({ "leaseId": lease_id, "fencingToken": token }),
        )
        .unwrap();
    assert_eq!(completed["status"], "completed");

    // Low-risk completion auto-enqueues code work for integration.
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(queue["queue"][0]["taskId"], task_id);
    assert_eq!(queue["queue"][0]["status"], "queued");

    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(processed["processed"], 1);
    assert_eq!(processed["results"][0]["status"], "merged");
    let integration_branch = processed["integrationBranch"].as_str().unwrap().to_string();
    assert_eq!(
        git(&repo, &["show", &format!("{integration_branch}:file.txt")]),
        "feature"
    );
    // The user's main branch is untouched.
    assert_eq!(std::fs::read_to_string(repo.join("file.txt")).unwrap(), "base\n");
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(queue["queue"][0]["status"], "merged");
    assert!(queue["queue"][0]["detail"].as_str().unwrap().len() >= 7);

    let worktrees = c
        .request("worktree.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(worktrees["worktrees"][0]["branch"], branch);
    assert_eq!(worktrees["worktrees"][0]["status"], "completed");
    let _ = member_id;
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn integration_conflict_returns_task_to_rework_and_keeps_first_merge() {
    let t = TestRoot::new("delivery-conflict");
    let (repo, root_path) = init_repo(&t);
    let root = SwarmRoot::at(&root_path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = start_swarm(&c, &repo, 2);
    let m1 = c
        .request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": "a", "capabilities": ["code"] }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let m2 = c
        .request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": "b", "capabilities": ["code"] }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_a = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "change A",
                "priority": 10,
                "risk": "low",
                "requiredCapabilities": ["code"],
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
                "title": "change B",
                "priority": 9,
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let wt_a = c
        .request("worktree.create", json!({ "taskId": task_a }))
        .unwrap();
    let wt_b = c
        .request("worktree.create", json!({ "taskId": task_b }))
        .unwrap();
    let path_a = wt_a["absolutePath"].as_str().unwrap().to_string();
    let path_b = wt_b["absolutePath"].as_str().unwrap().to_string();
    for (path, content) in [(&path_a, "change-a\n"), (&path_b, "change-b\n")] {
        std::fs::write(Path::new(path).join("file.txt"), content).unwrap();
        git(Path::new(path), &["add", "file.txt"]);
        git(Path::new(path), &["commit", "-m", "edit file"]);
    }

    // Complete both tasks (different workers hold the two leases).
    let mut assignees = Vec::new();
    for task in [&task_a, &task_b] {
        let detail = c.request("task.get", json!({ "taskId": task })).unwrap();
        let assignee = detail["task"]["assigneeMemberId"]
            .as_str()
            .unwrap()
            .to_string();
        assignees.push(assignee);
        let lease_id = detail["task"]["leaseId"].as_str().unwrap().to_string();
        let token = detail["leases"][0]["fencingToken"].as_i64().unwrap();
        c.request(
            "deliverable.add",
            json!({
                "taskId": task,
                "leaseId": lease_id,
                "fencingToken": token,
                "kind": "commit",
                "summary": "done",
                "evidence": {"selfCheck": "ok"},
            }),
        )
        .unwrap();
        c.request(
            "task.complete",
            json!({ "leaseId": lease_id, "fencingToken": token }),
        )
        .unwrap();
    }
    assignees.sort();
    assignees.dedup();
    assert_eq!(assignees.len(), 2);
    let _ = (&m1, &m2);
    let processed = c
        .request("integration.process", json!({ "swarmId": swarm_id }))
        .unwrap();
    // Maintenance may have drained one entry before the explicit process call.
    let results = processed["results"].as_array().cloned().unwrap_or_default();
    for result in &results {
        assert!(
            matches!(result["status"].as_str(), Some("merged" | "conflict")),
            "{result}"
        );
    }
    let integration_branch = processed["integrationBranch"].as_str().unwrap().to_string();
    // First change landed, conflicting change did not overwrite main or integration.
    assert_eq!(
        git(&repo, &["show", &format!("{integration_branch}:file.txt")]),
        "change-a"
    );
    assert_eq!(std::fs::read_to_string(repo.join("file.txt")).unwrap(), "base\n");

    let queue = c
        .request("integration.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let conflict_entry = queue["queue"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["taskId"] == task_b.as_str())
        .unwrap()
        .clone();
    assert_eq!(conflict_entry["status"], "conflict");
    assert!(conflict_entry["detail"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("conflict"));

    // Conflict returns the task to rework (possibly already re-dispatched as a new attempt).
    let detail_b = c.request("task.get", json!({ "taskId": task_b })).unwrap();
    assert!(matches!(
        detail_b["task"]["status"].as_str().unwrap(),
        "rework" | "assigned" | "in_progress"
    ));
    assert!(detail_b["task"]["attempt"].as_i64().unwrap() >= 2);
    let mut sub = c.subscribe(Some(0), None).unwrap();
    let mut kinds = Vec::new();
    loop {
        match sub.next(std::time::Duration::from_millis(200)).unwrap() {
            tango_swarm::client::StreamItem::Event(e) => kinds.push(e.kind),
            tango_swarm::client::StreamItem::Timeout => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(kinds.contains(&"integration.conflict".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"task.rework_required".to_string()), "{kinds:?}");
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
