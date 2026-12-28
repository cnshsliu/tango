mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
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

#[test]
fn production_acceptance_parallel_delivery_review_integration_and_verification() {
    let t = TestRoot::new("phase1-acceptance");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let repo = t.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "demo project\n").unwrap();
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
                "goal": "deliver alpha and beta modules with verification",
                "autonomy": "autonomous",
                "budgetCny": 80,
                "maxConcurrency": 2,
                "projectRoot": repo.display().to_string(),
                "baseRef": "main",
                "acceptance": [
                    { "id": "c1", "text": "both modules and verification are integrated", "required": true }
                ],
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
                    {
                        "ref": "alpha",
                        "title": "implement alpha module",
                        "description": "add alpha.txt",
                        "risk": "medium",
                        "requiredCapabilities": ["code"]
                    },
                    {
                        "ref": "beta",
                        "title": "implement beta module",
                        "description": "add beta.txt",
                        "risk": "medium",
                        "requiredCapabilities": ["code"]
                    },
                    {
                        "ref": "verify",
                        "title": "verify both modules",
                        "description": "check integrated alpha and beta and add verify.txt",
                        "risk": "low",
                        "requiredCapabilities": ["test"],
                        "dependsOn": ["alpha", "beta"]
                    }
                ]
            }),
        )
        .unwrap();
    let planned = plan["tasks"].as_array().unwrap();
    let alpha_task = planned[0]["taskId"].as_str().unwrap().to_string();
    let beta_task = planned[1]["taskId"].as_str().unwrap().to_string();
    let verify_task = planned[2]["taskId"].as_str().unwrap().to_string();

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

    // Add both implementers: the two independent tasks are dispatched in parallel.
    let impl_a = add_member("implementer", "impl-a", json!(["code"]));
    let impl_b = add_member("implementer", "impl-b", json!(["code"]));
    let reviewer = add_member("reviewer", "reviewer-1", json!(["review"]));
    let tester = add_member("tester", "tester-1", json!(["test"]));

    let tasks = c
        .request("task.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    let status_of = |id: &str| -> String {
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["taskId"] == id)
            .unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(status_of(&alpha_task), "assigned");
    assert_eq!(status_of(&beta_task), "assigned");
    assert_eq!(status_of(&verify_task), "pending");
    let coordinator = c
        .request("coordinator.status", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(coordinator["activeLeases"], 2);

    // The first parser is defective. The reviewer must execute the failing
    // check before the scheduler can dispatch the corrected attempt.
    const IMPLEMENT: &str = r#"set -eu
        if test "$TANGO_TASK_TITLE" = 'implement alpha module'; then
            printf 'alpha-v1\n' > alpha.txt
            guard=''
            if test "$TANGO_TASK_ATTEMPT" -gt 1; then guard='if (*s<48 || *s>57) return -1;'; fi
            echo "int parse(const char*s){int v=0; if(!*s)return -1; for(;*s;s++){ $guard if(v>999)return -1; v=v*10+*s-48;} return v;}" > parse.c
        else
            printf 'beta-v1\n' > beta.txt
            echo 'int price(int qty){return qty<0 ? -1 : qty*3-(qty/10)*2;}' > price.c
        fi"#;
    let commands = if cfg!(windows) {
        (
            "echo alpha-v1> alpha.txt",
            "echo beta-v1> beta.txt",
            "if exist alpha.txt (exit /b 0) else if exist beta.txt (exit /b 0) else exit /b 1",
            "(if not exist alpha.txt exit /b 1) & (if not exist beta.txt exit /b 1) & echo verified> verify.txt",
        )
    } else {
        (
            IMPLEMENT,
            IMPLEMENT,
            r#"set -eu
               export TMPDIR="$PWD"
               trap 'rm -f check.c check' EXIT
               if test "$TANGO_TASK_TITLE" = 'implement alpha module'; then
                 echo 'int parse(const char*); int main(void){return parse("x")!=-1 || parse("42")!=42;}' > check.c
                 cc parse.c check.c -o check
               else
                 echo 'int price(int); int main(void){return price(9)!=27 || price(10)!=28;}' > check.c
                 cc price.c check.c -o check
               fi
               ./check"#,
            r#"set -eu
               export TMPDIR="$PWD"
               echo 'int parse(const char*); int price(int); int main(int n,char**v){return n!=2 ? 255 : price(parse(v[1]));}' > main.c
               cc -Wall -Werror main.c parse.c price.c -o quote
               for pair in 0:0 1:3 10:28 21:59 12a:255 10000:255; do
                 code=0; ./quote "${pair%:*}" || code=$?; test "$code" = "${pair#*:}"
               done
               rm quote
               printf 'verified\n' > verify.txt"#,
        )
    };

    let spawn_worker = |member: &str, mode: &str, command: &str| {
        c.request(
            "worker.spawn",
            json!({
                "swarmId": swarm_id,
                "memberId": member,
                "program": bin(),
                "args": [
                    "worker", mode,
                    "--root", root_path.display().to_string(),
                    "--swarm", swarm_id,
                    "--member", member,
                    "--command", command,
                ],
                "cwd": t.path.display().to_string(),
            }),
        )
        .unwrap();
    };
    spawn_worker(&impl_a, "loop", commands.0);
    spawn_worker(&impl_b, "loop", commands.1);
    spawn_worker(&reviewer, "review-loop", commands.2);
    spawn_worker(&tester, "loop", commands.3);

    // Medium-risk implementation tasks require independent review; verification waits for both
    // predecessors to be reviewed and auto-integrated, then runs on the integration branch.
    assert!(
        wait_until(
            || {
                c.request("task.get", json!({ "taskId": verify_task }))
                    .map(|d| d["task"]["status"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(25)
        ),
        "verification task did not complete"
    );
    let integration_branch = format!("swarm/{swarm_id}/integration");
    assert!(
        wait_until(
            || {
                c.request("integration.list", json!({ "swarmId": swarm_id }))
                    .map(|v| {
                        v["queue"]
                            .as_array()
                            .map(|q| q.len() == 3 && q.iter().all(|row| row["status"] == "merged"))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            Duration::from_secs(20)
        ),
        "integration queue did not drain"
    );
    assert_eq!(
        git(
            &repo,
            &["show", &format!("{integration_branch}:verify.txt")]
        ),
        "verified"
    );
    assert_eq!(
        git(&repo, &["show", &format!("{integration_branch}:alpha.txt")]),
        "alpha-v1"
    );
    assert_eq!(
        git(&repo, &["show", &format!("{integration_branch}:beta.txt")]),
        "beta-v1"
    );

    // Both medium tasks were independently reviewed, not self-approved.
    let alpha_done = c
        .request("task.get", json!({ "taskId": alpha_task }))
        .unwrap();
    let beta_done = c
        .request("task.get", json!({ "taskId": beta_task }))
        .unwrap();
    assert_eq!(alpha_done["task"]["status"], "completed");
    assert_eq!(alpha_done["task"]["reviewPassed"], true);
    assert_eq!(alpha_done["task"]["reviewedBy"], reviewer);
    assert_eq!(beta_done["task"]["status"], "completed");
    assert_eq!(beta_done["task"]["reviewedBy"], reviewer);

    // Serial integration queue has merged all three branches.
    assert!(
        wait_until(
            || {
                c.request("integration.list", json!({ "swarmId": swarm_id }))
                    .map(|v| {
                        v["queue"]
                            .as_array()
                            .map(|q| q.len() == 3 && q.iter().all(|row| row["status"] == "merged"))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            },
            Duration::from_secs(10)
        ),
        "integration queue did not drain"
    );

    // Evaluate acceptance with integrated evidence; the Swarm then completes.
    c.request(
        "acceptance.evaluate",
        json!({
            "swarmId": swarm_id,
            "criterionId": "c1",
            "status": "satisfied",
            "evaluatedBy": "user",
            "evidence": {
                "integrationBranch": integration_branch,
                "files": ["alpha.txt", "beta.txt", "verify.txt"],
            },
        }),
    )
    .unwrap();
    assert!(
        wait_until(
            || {
                c.request("swarm.get", json!({ "swarmId": swarm_id }))
                    .map(|d| d["swarm"]["state"] == "completed")
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "swarm did not complete after acceptance"
    );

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
        "swarm.planned",
        "task.created",
        "task.reviewed",
        "integration.queued",
        "integration.merged",
        "acceptance.updated",
        "swarm.completed",
    ] {
        assert!(
            kinds.contains(&expected.to_string()),
            "missing {expected}: {kinds:?}"
        );
    }

    #[cfg(unix)]
    {
        assert_eq!(alpha_done["task"]["attempt"], 2);
        assert_eq!(beta_done["task"]["attempt"], 1);
        assert!(
            kinds
                .iter()
                .filter(|k| *k == "task.rework_required")
                .count()
                >= 1
        );
        for file in ["parse.c", "price.c", "main.c"] {
            assert!(!git(&repo, &["show", &format!("{integration_branch}:{file}")]).is_empty());
            assert!(!repo.join(file).exists());
        }
    }
    // The user's checkout and main branch are untouched by autonomous delivery.
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "demo project\n"
    );
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert!(!repo.join("alpha.txt").exists());
    assert!(!repo.join("beta.txt").exists());
    let _: Value = alpha_done;

    c.request("runtime.shutdown", json!({ "graceMs": 1000 }))
        .unwrap();
    srv.wait().unwrap();
}
