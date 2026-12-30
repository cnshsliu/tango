//! Real HQ Engine dispatch without HTTP, IPC, a supervisor or any model provider.
use super::{json, SwarmConfig, SwarmRoot, TestRoot, Value};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use tango_swarm::engine::{Engine, EngineHandle, SharedState};
use tango_swarm::lifecycle::{RuntimeLog, ShutdownSignal, SubscriptionLimits};
use tango_swarm::protocol::ErrorCode;
use tango_swarm::store::migrations::SCHEMA_VERSION_LATEST;
use tango_swarm::Store;

fn start(t: &TestRoot) -> EngineHandle {
    let root = SwarmRoot::at(&t.path);
    std::fs::create_dir_all(root.db_dir()).unwrap();
    let mut store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).unwrap();
    store.migrate().unwrap();
    let cfg = SwarmConfig::default();
    Engine::start(
        root.clone(),
        store,
        Arc::new(SharedState::new(
            "hq-test".into(),
            env!("CARGO_PKG_VERSION").into(),
            SCHEMA_VERSION_LATEST,
            0,
            Instant::now(),
            std::process::id(),
        )),
        Arc::new(ShutdownSignal::new()),
        RuntimeLog::open(&root, "error"),
        cfg.shutdown_grace_ms,
        SubscriptionLimits::default(),
        cfg.backup_keep,
        cfg.risk_policy,
        None,
        cfg.max_frame_bytes,
        false,
        None,
        Duration::from_secs(60),
    )
    .unwrap()
}

#[test]
fn feedback_is_owner_scoped_and_replay_safe_across_restart() {
    let t = TestRoot::new("hq-feedback");
    let engine = start(&t);
    let rpc = |method: &str, args| engine.dashboard_call(method, args).unwrap();
    let create = || {
        rpc(
            "swarm.create",
            json!({"goal":"QA","autonomy":"guarded","budgetCny":10,
                "mode":"research","tasks":[{"title":"check"}]}),
        )
    };
    let project = create();
    let id = &project["swarmId"];
    let task = &project["tasks"][0]["taskId"];
    let add = |name| {
        rpc(
            "member.add",
            json!({"swarmId":id,"name":name,"role":"implementer"}),
        )["memberId"]
            .clone()
    };
    let members = [add("A"), add("B")];
    let detail = || rpc("task.get", json!({"taskId":task}));
    let before = detail();
    let member = &before["task"]["assigneeMemberId"];
    let peer = members.iter().find(|m| *m != member).unwrap();
    for m in &members {
        rpc("member.heartbeat", json!({"memberId":m}));
    }
    let mut args = json!({"swarmId":id,"recipientMemberId":member,"taskId":task,
        "kind":"warning","idempotencyKey":"first"});
    for (field, value) in [
        ("swarmId", create()["swarmId"].clone()),
        ("recipientMemberId", peer.clone()),
        ("memberSessionToken", json!("synthetic")),
        ("senderMemberId", member.clone()),
        ("text", json!("override")),
        ("taskId", Value::Null),
    ] {
        let mut bad = args.clone();
        bad[field] = value;
        assert!(
            engine.dashboard_call("message.direct", bad).is_err(),
            "{field}"
        );
    }
    let first = rpc("message.direct", args.clone());
    args["idempotencyKey"] = json!("merged");
    let second = rpc("message.direct", args.clone());
    assert_eq!(first["messageId"], second["messageId"]);
    assert_eq!(second["count"], 2);
    assert_eq!(before["task"], detail()["task"]);
    engine.shutdown().unwrap();
    let restarted = start(&t);
    let replay = restarted.dashboard_call("message.direct", args).unwrap();
    assert_eq!(replay["duplicate"], true);
    assert_eq!(replay["messageId"], first["messageId"]);
    let list = restarted
        .dashboard_call("message.list", json!({"swarmId":id}))
        .unwrap();
    let rows = list["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row["senderMemberId"],
        format!("owner:{}", id.as_str().unwrap())
    );
    assert_eq!(&row["recipientMemberId"], member);
    assert_eq!(&row["taskId"], task);
    assert_eq!(row["payload"]["count"], 2);
    assert_eq!(row["intent"], "notification");
    assert_eq!(row["receipt"], "queued");
    restarted.shutdown().unwrap();
}

#[test]
fn owner_messages_hold_handback_and_retry() {
    let t = TestRoot::new("hq-owner");
    let engine = start(&t);
    let rpc = |method: &str, args| {
        engine
            .dashboard_call(method, args)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"))
    };
    let project = rpc(
        "swarm.create",
        json!({"goal":"协作","autonomy":"guarded","budgetCny":10,"maxAttempts":1,
            "mode":"research","tasks":[{"title":"检查"}]}),
    );
    let id = project["swarmId"].clone();
    let add = |name| {
        rpc(
            "member.add",
            json!({"swarmId":id,"name":name,"role":"implementer"}),
        )["memberId"]
            .clone()
    };
    let members = [add("甲"), add("乙")];
    let task = project["tasks"][0]["taskId"].clone();
    let target = json!({"swarmId":id,"taskId":task});
    let detail = || rpc("task.get", json!({"taskId":task}));
    let recipient = &detail()["task"]["assigneeMemberId"];
    for kind in ["chat", "supplement", "steer"] {
        let mut args = json!({"swarmId":id,"recipientMemberId":recipient,"kind":kind,"text":kind,"idempotencyKey":kind});
        if kind != "chat" {
            args["taskId"] = task.clone();
        }
        assert!(rpc("message.direct", args)["messageId"].is_string());
    }
    let goal = rpc("swarm.get", json!({"swarmId":id}))["swarm"]["goalVersion"].clone();
    let meeting = rpc(
        "message.discuss",
        json!({"swarmId":id,"goalVersion":goal,"memberIds":members,"kind":"meeting","text":"讨论","idempotencyKey":"m"}),
    );
    assert_eq!(
        rpc(
            "message.discuss",
            json!({"swarmId":id,"goalVersion":goal,"threadId":meeting["threadId"],"expectedVersion":meeting["version"],"kind":"decision","text":"通过","idempotencyKey":"d"})
        )["version"],
        2
    );
    assert_eq!(
        rpc(
            "message.discuss",
            json!({"swarmId":id,"goalVersion":goal,"kind":"broadcast","text":"通知","idempotencyKey":"b"})
        )["recipientCount"],
        2
    );
    assert_eq!(
        rpc("message.list", json!({"swarmId":id}))["messages"]
            .as_array()
            .unwrap()
            .len(),
        9
    );
    assert_eq!(rpc("task.pause", target.clone())["status"], "paused");
    let workspace = t
        .path
        .join("workspaces")
        .join(id.as_str().unwrap())
        .join(task.as_str().unwrap())
        .join("1");
    std::fs::create_dir_all(&workspace).unwrap();
    let pack = rpc("task.humanTakeover", target.clone());
    assert_eq!(pack["workspace"], json!(workspace));
    assert!(engine
        .dashboard_call("task.resume", target.clone())
        .is_err());
    let mut back = json!({"swarmId":id,"taskId":task,"version":pack["version"],"editorClosed":false,"outcome":"abandon","note":"交还"});
    assert!(engine
        .dashboard_call("task.handback", back.clone())
        .is_err());
    back["editorClosed"] = json!(true);
    rpc("task.handback", back);
    assert_eq!(detail()["humanHandoff"]["outcome"], "abandon");
    assert_eq!(rpc("task.resume", target)["status"], "assigned");
    let d = detail();
    let lease = d["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["leaseId"] == d["task"]["leaseId"])
        .unwrap();
    rpc(
        "task.fail",
        json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"reason":"测试"}),
    );
    assert_eq!(detail()["task"]["status"], "paused");
    let retry = json!({"taskId":task,"changedBy":"dashboard-user","reason":"已修复"});
    assert_eq!(rpc("task.retry", retry.clone())["maxAttempts"], 2);
    assert!(engine.dashboard_call("task.retry", retry).is_err());
    assert_eq!(detail()["task"]["attempt"], 2);
    let audit = rpc(
        "audit.query",
        json!({"swarmId":id,"strictScope":true,"limit":100}),
    );
    for (kind, count) in [
        ("message.sent", 9),
        ("message.discussion", 3),
        ("task.paused", 2),
        ("task.resume_requested", 1),
        ("task.human_takeover", 1),
        ("task.handback", 1),
        ("task.retry", 1),
    ] {
        assert_eq!(
            audit["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == kind)
                .count(),
            count,
            "{kind}"
        );
    }
    engine.shutdown().unwrap();
}

#[test]
fn lifecycle_and_competing_decisions_survive_restart() {
    let t = TestRoot::new("hq");
    let engine = start(&t);
    let rpc = |method: &str, args| {
        engine
            .dashboard_call(method, args)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"))
    };
    let mut plan = rpc(
        "swarm.define",
        json!({"goal":"验收", "acceptance":[{"text":"有证据"}]}),
    )["definition"]
        .clone();
    assert_eq!(rpc("swarm.list", json!({}))["swarms"], json!([]));
    plan["autonomy"] = json!("guarded");
    plan["budgetCny"] = json!(10);
    plan["creationSource"] = json!("hq");
    let id = rpc("swarm.create", plan)["swarmId"].clone();
    let scope = json!({"swarmId":id});
    assert_eq!(rpc("coordinator.status", scope.clone())["state"], "running");
    rpc(
        "swarm.setBudget",
        json!({"swarmId":id,"budgetCny":15,"reason":"复核","changedBy":"dashboard-user"}),
    );
    assert_eq!(rpc("budget.status", scope.clone())["budgetCny"], 15.0);
    rpc("swarm.pause", json!({"swarmId":id,"reason":"维护"}));
    let paused = rpc("swarm.get", scope.clone());
    assert_eq!(paused["swarm"]["state"], "paused");
    assert_eq!(paused["swarm"]["pauseReason"], "维护");
    assert_eq!(rpc("swarm.resume", scope.clone())["state"], "running");

    // Setup via Engine only. No high-risk operation or worker is executed.
    let request =
        || rpc("approval.request", json!({"swarmId":id,"kind":"qa"}))["approvalId"].clone();
    let denied = request();
    let decide = |aid: &Value, yes: bool| {
        engine.dashboard_call("approval.decide",json!({"approvalId":aid,"approved":yes,"decidedBy":"dashboard-user","reason":if yes {"同意"} else {"拒绝"}}))
    };
    assert_eq!(decide(&denied, false).unwrap()["status"], "denied");
    assert_eq!(decide(&denied, true).unwrap_err().code, ErrorCode::Conflict);
    let granted = request();
    assert_eq!(decide(&granted, true).unwrap()["status"], "approved");
    assert_eq!(
        decide(&granted, false).unwrap_err().code,
        ErrorCode::Conflict
    );
    let race = request();
    let gate = Barrier::new(2);
    let vote = |yes| {
        gate.wait();
        decide(&race, yes)
    };
    let approved = std::thread::scope(|s| {
        let peer = s.spawn(|| vote(true));
        let no = vote(false);
        let yes = peer.join().unwrap();
        let winner = yes.is_ok();
        let (won, lost) = if winner { (yes, no) } else { (no, yes) };
        assert_eq!(lost.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(
            won.unwrap()["status"],
            if winner { "approved" } else { "denied" }
        );
        winner
    });
    assert_eq!(rpc("swarm.cancel", scope.clone())["state"], "cancelled");
    engine.shutdown().unwrap();
    let reopened = start(&t);
    let read = |method| reopened.dashboard_call(method, scope.clone()).unwrap();
    assert_eq!(read("swarm.get")["swarm"]["state"], "cancelled");
    let list = read("approval.list");
    let audit = reopened
        .dashboard_call(
            "audit.query",
            json!({"swarmId":id,"strictScope":true,"limit":100}),
        )
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    for kind in [
        "swarm.created",
        "swarm.budget_changed",
        "swarm.paused",
        "swarm.resumed",
        "swarm.cancelled",
    ] {
        let hits: Vec<_> = events.iter().filter(|e| e["kind"] == kind).collect();
        assert_eq!(hits.len(), 1, "{kind}");
        assert_eq!(hits[0]["payload"]["swarmId"], id);
    }
    for (aid, yes) in [(denied, false), (granted, true), (race, approved)] {
        let row = list["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["approvalId"] == aid)
            .unwrap();
        assert_eq!(row["status"], if yes { "approved" } else { "denied" });
        let hits: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "approval.decided" && e["payload"]["approvalId"] == aid)
            .collect();
        assert_eq!(hits.len(), 1);
        let p = &hits[0]["payload"];
        assert_eq!(p["approved"], yes);
        assert_eq!(p["reason"], if yes { "同意" } else { "拒绝" });
        assert_eq!(p["decidedBy"], "dashboard-user");
    }
    reopened.shutdown().unwrap();
}
