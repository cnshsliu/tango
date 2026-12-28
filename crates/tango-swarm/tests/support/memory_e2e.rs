//! End-to-end coverage for the five-layer evidence memory behind the Runtime's local IPC.
//!
//! Everything here goes through a real `RunningServer` + `Client`, so it exercises the
//! wiring the memory module cannot see on its own: `memory.*` routing inside the Engine's
//! write transaction, the events that must commit with it, the maintenance sweep, and the
//! content-addressed store the CAS rule reads from. Evidence is produced by the
//! runtime-owned report publication (`deliverable.add` + `reportText`), never by a test
//! reaching into the database.
//!
//! The guards under test are the ones that make the memory layers trustworthy:
//! verified/confirmed/promoted standing may never survive a re-wording of the claim
//! without fresh evidence, a global entry may not be re-identified through an edit, and
//! scope isolation (member / task / swarm / project) has to hold from the client side.

mod common;
use common::{wait_until, TestRoot};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::objects::{sha256_hex, ObjectStore};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn start(t: &TestRoot) -> RunningServer {
    RunningServer::start(ServerOptions::new(runtime_root(t), SwarmConfig::default())).unwrap()
}

fn runtime_dir(t: &TestRoot) -> PathBuf {
    t.path.join("runtime")
}

fn runtime_root(t: &TestRoot) -> SwarmRoot {
    SwarmRoot::at(runtime_dir(t))
}

fn create_swarm(c: &Client, goal: &str, project_root: Option<&Path>) -> String {
    let mut params = json!({
        "goal": goal,
        "autonomy": "guarded",
        "budgetCny": 20,
        "acceptance": [{"id": "a1", "text": "memory traceable"}],
    });
    if let Some(root) = project_root {
        params["projectRoot"] = json!(root.to_str().unwrap());
    }
    c.request("swarm.create", params).unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string()
}

fn add_member(c: &Client, swarm_id: &str, name: &str, capability: &str) -> String {
    c.request(
        "member.add",
        json!({
            "swarmId": swarm_id,
            "role": if capability == "research" { "researcher" } else { "implementer" },
            "name": name,
            "capabilities": [capability],
        }),
    )
    .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
}

fn create_task(c: &Client, swarm_id: &str, title: &str, capability: &str) -> String {
    c.request(
        "task.create",
        json!({
            "swarmId": swarm_id,
            "title": title,
            "description": format!("{title} with traceable evidence"),
            "requiredCapabilities": [capability],
        }),
    )
    .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string()
}

struct Lease {
    id: String,
    token: i64,
}

fn take_lease(c: &Client, task_id: &str) -> Lease {
    let detail = c.request("task.get", json!({ "taskId": task_id })).unwrap();
    Lease {
        id: detail["task"]["leaseId"].as_str().unwrap().to_string(),
        token: detail["leases"][0]["fencingToken"].as_i64().unwrap(),
    }
}

/// Publishes a report the way a worker does: the Runtime turns `reportText` into CAS
/// bytes and registers the digest, so the resulting deliverable is checkable evidence.
fn publish_report(c: &Client, task_id: &str, lease: &Lease, text: &str) -> (String, String) {
    let added = c
        .request(
            "deliverable.add",
            json!({
                "taskId": task_id,
                "leaseId": lease.id,
                "fencingToken": lease.token,
                "kind": "report",
                "reportText": text,
                "summary": "report submitted for memory evidence",
                "evidence": {"checked": "2026-12-27"},
            }),
        )
        .unwrap();
    (
        added["deliverableId"].as_str().unwrap().to_string(),
        added["digest"].as_str().unwrap().to_string(),
    )
}

fn memory_get(c: &Client, params: Value) -> Value {
    c.request("memory.get", params).unwrap()
}

fn ids(entries: &Value) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["memoryId"].as_str().map(str::to_string))
        .collect()
}

fn kinds(events: &Value) -> Vec<String> {
    events
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn captured_memory_verifies_against_runtime_published_report_and_survives_restart() {
    let t = TestRoot::new("memory-e2e-cas");
    let root = runtime_root(&t);
    let project = t.path.join("project-alpha");
    std::fs::create_dir_all(&project).unwrap();
    let srv = start(&t);
    let c = Client::connect_local(&root).unwrap();

    let swarm = create_swarm(&c, "market evidence with traceable memory", Some(&project));
    let member = add_member(&c, &swarm, "ana", "research");
    let task = create_task(&c, &swarm, "Collect vendor pricing evidence", "research");
    let lease = take_lease(&c, &task);

    let report = "# Vendor pricing\n- acme: 12 CNY per unit, checked 2026-12-27\n";
    let (deliverable, digest) = publish_report(&c, &task, &lease, report);
    assert_eq!(digest, sha256_hex(report.as_bytes()));
    assert!(
        ObjectStore::new(&root).read_verified(&digest).is_ok(),
        "reportText must be published as content-addressed bytes"
    );

    let body = "Acme charges 12 CNY per unit as of 2026-12-27";
    let captured = c
        .request(
            "memory.capture",
            json!({
                "layer": "task",
                "swarmId": swarm,
                "taskId": task,
                "key": "finding.acme-price",
                "title": "Acme unit price",
                "body": body,
                "kind": "fact",
                "createdBy": member,
                "evidence": [{"kind": "deliverable", "deliverableId": deliverable, "origin": member}],
            }),
        )
        .unwrap();
    assert_eq!(
        captured["status"], "discovered",
        "capture never claims proof"
    );
    assert_eq!(captured["evidenceCount"], json!(1));
    let mem = captured["memoryId"].as_str().unwrap().to_string();

    let entry = memory_get(&c, json!({ "memoryId": mem }));
    assert_eq!(entry["status"], "discovered");
    assert_eq!(entry["evidence"].as_array().unwrap().len(), 1);
    let evidence = &entry["evidence"][0];
    assert_eq!(evidence["digest"], digest);
    assert_eq!(
        evidence["verified"],
        json!(true),
        "deliverable evidence resolves to the deliverable's own CAS digest"
    );
    assert_eq!(
        ObjectStore::new(&root).read_verified(&digest).unwrap(),
        report.as_bytes()
    );

    // A digest that contradicts the deliverable's bytes is refused, and an unregistered
    // digest can never verify: the CAS store is the only proof.
    let mismatch = c
        .request(
            "memory.capture",
            json!({
                "layer": "task",
                "swarmId": swarm,
                "taskId": task,
                "key": "finding.mismatch",
                "title": "Contradicting digest",
                "body": "same claim, wrong digest",
                "evidence": [{
                    "kind": "deliverable",
                    "deliverableId": deliverable,
                    "digest": sha256_hex(b"some other report entirely")
                }],
            }),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::Conflict);
    let unregistered = c
        .request(
            "memory.capture",
            json!({
                "layer": "task",
                "swarmId": swarm,
                "taskId": task,
                "key": "finding.ghost",
                "title": "Digest with no bytes",
                "body": "claimed evidence that was never published",
                "evidence": [{"kind": "code", "digest": "0".repeat(64)}],
            }),
        )
        .unwrap();
    let ghost = memory_get(&c, json!({ "memoryId": unregistered["memoryId"] }));
    assert_eq!(ghost["evidence"][0]["verified"], json!(false));
    assert_eq!(
        c.request(
            "memory.verify",
            json!({ "memoryId": unregistered["memoryId"] })
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict,
        "verify requires evidence the CAS store can still prove"
    );

    let verified = c
        .request(
            "memory.verify",
            json!({ "memoryId": mem, "updatedBy": "user" }),
        )
        .unwrap();
    assert_eq!(verified["status"], "verified");
    assert!(verified["confidence"].as_f64().unwrap() >= 0.75);

    let context = c
        .request(
            "memory.context",
            json!({ "swarmId": swarm, "memberId": member, "taskId": task }),
        )
        .unwrap();
    assert!(ids(&context["entries"]).contains(&mem));

    // The write and its audit events commit together, and the entry body never enters the
    // event log - only ids, the digest and the lifecycle transition.
    let audit = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm, "kind": "memory.*", "limit": 200 }),
        )
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    assert!(kinds(&audit["events"]).contains(&"memory.captured".to_string()));
    assert!(kinds(&audit["events"]).contains(&"memory.verified".to_string()));
    let captured_event = events
        .iter()
        .find(|e| e["kind"] == "memory.captured")
        .expect("capture event committed with the write");
    assert_eq!(
        captured_event["payload"]["bodyDigest"],
        sha256_hex(body.as_bytes())
    );
    assert_eq!(captured_event["payload"]["layer"], "task");
    assert_eq!(captured_event["payload"]["memoryId"], mem);
    // The event is indexed by the scope it belongs to, so `audit.query` can show the
    // knowledge change next to the task that produced it.
    let by_task = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm, "taskId": task, "kind": "memory.captured" }),
        )
        .unwrap();
    let indexed = by_task["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["payload"]["memoryId"] == json!(mem))
        .count();
    assert_eq!(indexed, 1, "the capture event must be indexed by its task");
    for event in events {
        assert!(
            !event["payload"].to_string().contains(body),
            "memory bodies must not enter the audit log: {event}"
        );
    }

    // Restart: rows, evidence and standing come back from the store intact.
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
    let srv = start(&t);
    let c = Client::connect_local(&root).unwrap();
    let after_restart = memory_get(
        &c,
        json!({"layer": "task", "swarmId": swarm, "taskId": task, "key": "finding.acme-price"}),
    );
    assert_eq!(after_restart["memoryId"], mem);
    assert_eq!(after_restart["status"], "verified");
    assert_eq!(after_restart["evidence"][0]["verified"], json!(true));

    let revalidated = c
        .request(
            "memory.revalidate",
            json!({ "memoryId": mem, "updatedBy": "user" }),
        )
        .unwrap();
    assert_eq!(revalidated["status"], "verified");
    let entry = memory_get(&c, json!({ "memoryId": mem }));
    assert_eq!(entry["revalidationCount"].as_i64().unwrap(), 1);
    assert!(entry["lastRevalidatedAtMs"].is_number());

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn memory_scopes_isolate_members_tasks_swarms_and_projects() {
    let t = TestRoot::new("memory-e2e-scopes");
    let root = runtime_root(&t);
    let project_a = t.path.join("project-alpha");
    let project_b = t.path.join("project-beta");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let srv = start(&t);
    let c = Client::connect_local(&root).unwrap();

    let swarm_a = create_swarm(&c, "alpha delivery", Some(&project_a));
    let swarm_b = create_swarm(&c, "beta delivery", Some(&project_b));
    let member_a = add_member(&c, &swarm_a, "ana", "code");
    let member_b = add_member(&c, &swarm_a, "bob", "code");
    let task_a = create_task(&c, &swarm_a, "Wire the ingest endpoint", "code");

    // Agent layer: private to one member of one swarm.
    let private = c
        .request(
            "memory.capture",
            json!({
                "layer": "agent",
                "swarmId": swarm_a,
                "memberId": member_a,
                "key": "note.reproducer",
                "title": "How to reproduce",
                "body": "run the ingest fixture twice to see the duplicate row",
                "createdBy": member_a,
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_a})
        )
        .unwrap()["entries"])
    .contains(&private));
    assert!(!ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_b})
        )
        .unwrap()["entries"])
    .contains(&private));
    let only_owner = c
        .request(
            "memory.list",
            json!({"layer": "agent", "swarmId": swarm_a, "memberId": member_b}),
        )
        .unwrap();
    assert_eq!(only_owner["total"].as_i64().unwrap(), 0);

    // Task layer: only served when the caller names the task.
    let task_note = c
        .request(
            "memory.capture",
            json!({
                "layer": "task",
                "swarmId": swarm_a,
                "taskId": task_a,
                "key": "decision.retry-window",
                "title": "Retry window",
                "body": "the ingest retry window is 30 seconds",
                "kind": "decision",
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_b})
        )
        .unwrap()["entries"])
    .contains(&task_note));
    assert!(ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_b, "taskId": task_a})
        )
        .unwrap()["entries"])
    .contains(&task_note));

    // Swarm layer with an audience: relevant members only.
    let shared = c
        .request(
            "memory.capture",
            json!({
                "layer": "swarm",
                "swarmId": swarm_a,
                "key": "interface.ingest-payload",
                "title": "Ingest payload changed",
                "body": "the ingest payload now requires a batch id",
                "kind": "interface_change",
                "audience": [member_b],
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_b})
        )
        .unwrap()["entries"])
    .contains(&shared));
    assert!(!ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_a})
        )
        .unwrap()["entries"])
    .contains(&shared));

    // Project layer: isolated by the digest of the project root, never by path.
    let project_entry = c
        .request(
            "memory.capture",
            json!({
                "layer": "project",
                "swarmId": swarm_a,
                "key": "convention.batch-id",
                "title": "Batch id convention",
                "body": "every ingest call must carry a batch id",
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    let entry = memory_get(&c, json!({ "memoryId": project_entry }));
    assert_eq!(
        entry["projectDigest"],
        sha256_hex(project_a.to_str().unwrap().as_bytes())
    );
    assert!(
        entry["swarmId"].is_null(),
        "project rows carry no swarm identity"
    );
    let rendered = entry.to_string();
    assert!(
        !rendered.contains(project_a.to_str().unwrap()),
        "the raw project path must never be stored"
    );
    assert!(ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_a, "memberId": member_a})
        )
        .unwrap()["entries"])
    .contains(&project_entry));
    // `swarm_b` gets a member whose name is deliberately unusual: the de-identification
    // screen matches member names as substrings, so short names like "cy" would flag
    // ordinary words ("idempotency") in later global captures.
    let member_c = add_member(&c, &swarm_b, "dee", "code");
    assert!(!ids(&c
        .request(
            "memory.context",
            json!({"swarmId": swarm_b, "memberId": member_c})
        )
        .unwrap()["entries"])
    .contains(&project_entry));
    assert_eq!(
        c.request("memory.list", json!({"swarmId": swarm_b}))
            .unwrap()["total"]
            .as_i64()
            .unwrap(),
        0,
        "one swarm cannot list another swarm's memory"
    );
    let other_project = c
        .request(
            "memory.list",
            json!({"layer": "project", "projectDigest": sha256_hex(project_b.to_str().unwrap().as_bytes())}),
        )
        .unwrap();
    assert_eq!(other_project["total"].as_i64().unwrap(), 0);

    // No unscoped dumps: a layer name alone is not a scope.
    for params in [
        json!({"layer": "agent"}),
        json!({"layer": "task"}),
        json!({"layer": "swarm"}),
        json!({"layer": "project"}),
        json!({}),
    ] {
        assert_eq!(
            c.request("memory.list", params.clone()).unwrap_err().code,
            ErrorCode::InvalidRequest,
            "{params} must not dump memory across scopes"
        );
    }

    // Scope ids are checked against reality.
    assert_eq!(
        c.request(
            "memory.capture",
            json!({"layer": "swarm", "swarmId": "swarm-nope", "key": "k", "title": "t", "body": "b"})
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        c.request(
            "memory.capture",
            json!({"layer": "agent", "swarmId": swarm_a, "memberId": "member-nope", "key": "k", "title": "t", "body": "b"})
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        c.request(
            "memory.capture",
            json!({"layer": "task", "swarmId": swarm_a, "taskId": "task-nope", "key": "k", "title": "t", "body": "b"})
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    // An agent-call-shaped envelope never reaches the memory module.
    assert_eq!(
        c.request(
            "memory.capture",
            json!({"action": "memory_capture", "memberSessionToken": "x", "layer": "swarm", "swarmId": swarm_a, "key": "k", "title": "t", "body": "b"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Forbidden
    );

    // Global layer: explicit attestation, screened against the Runtime's own data.
    assert_eq!(
        c.request(
            "memory.capture",
            json!({"layer": "global", "key": "g1", "title": "t", "body": "a general lesson"})
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidRequest
    );
    let leak = c
        .request(
            "memory.capture",
            json!({
                "layer": "global",
                "key": "g1",
                "title": "Where the config lives",
                "body": format!("keep the env file beside {}", project_a.to_str().unwrap()),
                "deidentified": true,
            }),
        )
        .unwrap_err();
    assert_eq!(leak.code, ErrorCode::Conflict);
    assert_eq!(leak.details["issues"], json!(["project_path"]));
    assert!(!format!("{leak:?}").contains("env file beside"));

    let global = c
        .request(
            "memory.capture",
            json!({
                "layer": "global",
                "key": "g1",
                "title": "Batch ingest lesson",
                "body": "require an idempotency key on any endpoint that accepts a batch",
                "deidentified": true,
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    // Global experience reaches every swarm; project memory does not.
    for swarm in [&swarm_a, &swarm_b] {
        assert!(ids(&c
            .request("memory.context", json!({"swarmId": swarm}))
            .unwrap()["entries"])
        .contains(&global));
    }

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn promotion_and_confirm_follow_evidence_and_the_global_layer_stays_deidentified() {
    let t = TestRoot::new("memory-e2e-promotion");
    let root = runtime_root(&t);
    let project = t.path.join("project-alpha");
    std::fs::create_dir_all(&project).unwrap();
    let srv = start(&t);
    let c = Client::connect_local(&root).unwrap();

    let swarm = create_swarm(&c, "pricing research", Some(&project));
    let member = add_member(&c, &swarm, "ana", "research");
    let task = create_task(&c, &swarm, "Compare vendor tiers", "research");
    let lease = take_lease(&c, &task);
    let report = "# Vendor tiers\n- acme basic: 12 CNY/unit\n";
    let (deliverable, digest) = publish_report(&c, &task, &lease, report);

    // A conclusion captured with the report as its evidence.
    let claim = format!(
        "acme basic tier costs 12 CNY per unit; worksheet at {}",
        project.to_str().unwrap()
    );
    let captured = c
        .request(
            "memory.capture",
            json!({
                "layer": "agent",
                "swarmId": swarm,
                "memberId": member,
                "key": "conclusion.acme-tier",
                "title": "Acme basic tier",
                "body": claim,
                "kind": "conclusion",
                "status": "hypothesis",
                "createdBy": member,
            }),
        )
        .unwrap();
    let agent_entry = captured["memoryId"].as_str().unwrap().to_string();
    assert_eq!(captured["status"], "hypothesis");

    // Nothing can be confirmed or promoted before there is proof.
    assert_eq!(
        c.request("memory.confirm", json!({ "memoryId": agent_entry }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        c.request(
            "memory.promote",
            json!({"memoryId": agent_entry, "targetLayer": "task", "taskId": task})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );

    c.request(
        "memory.verify",
        json!({"memoryId": agent_entry, "evidence": [{"kind": "deliverable", "deliverableId": deliverable, "origin": member}]}),
    )
    .unwrap();
    // The same origin is not independent confirmation.
    assert_eq!(
        c.request(
            "memory.confirm",
            json!({"memoryId": agent_entry, "evidence": [{"kind": "review", "digest": digest, "origin": member}]})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    let confirmed = c
        .request(
            "memory.confirm",
            json!({"memoryId": agent_entry, "evidence": [{"kind": "review", "digest": digest, "origin": "reviewer"}]}),
        )
        .unwrap();
    assert_eq!(confirmed["status"], "confirmed");
    assert!(confirmed["confidence"].as_f64().unwrap() >= 0.9);

    // Adjacent-only promotion: agent -> task -> swarm -> project.
    assert_eq!(
        c.request(
            "memory.promote",
            json!({"memoryId": agent_entry, "targetLayer": "swarm"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict,
        "agent memory may not skip the task layer"
    );
    let to_task = c
        .request(
            "memory.promote",
            json!({"memoryId": agent_entry, "targetLayer": "task"}),
        )
        .unwrap_err();
    assert_eq!(
        to_task.code,
        ErrorCode::InvalidRequest,
        "task target needs a taskId"
    );
    let task_copy = c
        .request(
            "memory.promote",
            json!({"memoryId": agent_entry, "targetLayer": "task", "taskId": task}),
        )
        .unwrap();
    assert_eq!(task_copy["layer"], "task");
    assert_eq!(task_copy["status"], "promoted");
    let swarm_copy = c
        .request(
            "memory.promote",
            json!({"memoryId": task_copy["memoryId"], "targetLayer": "swarm"}),
        )
        .unwrap();
    let project_copy = c
        .request(
            "memory.promote",
            json!({"memoryId": swarm_copy["memoryId"], "targetLayer": "project"}),
        )
        .unwrap();
    assert_eq!(project_copy["layer"], "project");
    let promoted = memory_get(&c, json!({ "memoryId": project_copy["memoryId"] }));
    assert_eq!(promoted["provenance"]["sourceLayer"], "swarm");
    assert_eq!(
        promoted["provenance"]["sourceEntryId"],
        swarm_copy["memoryId"]
    );
    assert_eq!(
        promoted["projectDigest"],
        sha256_hex(project.to_str().unwrap().as_bytes())
    );
    assert_eq!(
        promoted["evidence"][0]["verified"],
        json!(true),
        "evidence is re-checked on the way up"
    );

    // One project cannot write into another, and the global layer needs both the
    // attestation and a de-identified body.
    assert_eq!(
        c.request(
            "memory.promote",
            json!({
                "memoryId": swarm_copy["memoryId"],
                "targetLayer": "project",
                "projectDigest": sha256_hex(b"/somewhere/else")
            })
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        c.request(
            "memory.promote",
            json!({"memoryId": project_copy["memoryId"], "targetLayer": "global"})
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidRequest
    );
    let still_identifying = c
        .request(
            "memory.promote",
            json!({"memoryId": project_copy["memoryId"], "targetLayer": "global", "deidentified": true}),
        )
        .unwrap_err();
    assert_eq!(still_identifying.code, ErrorCode::Conflict);
    assert_eq!(still_identifying.details["issues"], json!(["project_path"]));

    // Re-wording the project copy strips its proof (no fresh evidence in the edit), so the
    // step up to `global` is blocked until the corrected claim is verified again.
    let cleaned = c
        .request(
            "memory.edit",
            json!({"memoryId": project_copy["memoryId"], "body": "require a unit price quote before committing to a tier"}),
        )
        .unwrap();
    assert_eq!(cleaned["status"], "hypothesis");
    assert_eq!(
        c.request(
            "memory.promote",
            json!({"memoryId": cleaned["memoryId"], "targetLayer": "global", "deidentified": true})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    let reverified = c
        .request(
            "memory.edit",
            json!({
                "memoryId": cleaned["memoryId"],
                "body": "require a written unit price quote before committing to a tier",
                "evidence": [{"kind": "deliverable", "deliverableId": deliverable, "origin": member}]
            }),
        )
        .unwrap();
    assert_eq!(reverified["status"], "verified");
    let global_copy = c
        .request(
            "memory.promote",
            json!({"memoryId": reverified["memoryId"], "targetLayer": "global", "deidentified": true}),
        )
        .unwrap();
    assert_eq!(global_copy["layer"], "global");
    let global_entry = memory_get(&c, json!({ "memoryId": global_copy["memoryId"] }));
    assert_eq!(global_entry["provenance"]["sourceLayer"], "project");
    assert!(global_entry["swarmId"].is_null() && global_entry["projectDigest"].is_null());

    // The engine sweep marks a verified entry whose revalidation came due as stale, and
    // `memory.revalidate` only restores it while the CAS bytes are still there.
    let due = c
        .request(
            "memory.capture",
            json!({
                "layer": "swarm",
                "swarmId": swarm,
                "key": "note.renewal-window",
                "title": "Renewal window",
                "body": "acme renews tiers every 12 months",
                "revalidateAfterMs": now_ms() - 1_000,
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "memory.verify",
        json!({"memoryId": due, "evidence": [{"kind": "deliverable", "deliverableId": deliverable}]}),
    )
    .unwrap();
    assert!(
        wait_until(
            || memory_get(&c, json!({ "memoryId": due }))["status"] == json!(("stale")),
            Duration::from_secs(10)
        ),
        "the maintenance sweep should mark revalidation-due entries stale"
    );
    let stale_entry = memory_get(&c, json!({ "memoryId": due }));
    assert_eq!(stale_entry["priorStatus"], "verified");
    let context = c
        .request("memory.context", json!({ "swarmId": swarm }))
        .unwrap();
    let served = context["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["memoryId"] == due)
        .expect("stale knowledge is still delivered, flagged");
    assert_eq!(served["needsRevalidation"], json!(true));
    c.request("memory.revalidate", json!({ "memoryId": due }))
        .unwrap();
    assert_eq!(
        memory_get(&c, json!({ "memoryId": due }))["status"],
        "verified"
    );

    // Lose the bytes and the whole chain stops being promotable; put them back and it is
    // revalidatable again.
    let path = ObjectStore::new(&root).path_for(&digest);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        c.request(
            "memory.revalidate",
            json!({ "memoryId": global_copy["memoryId"] })
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict,
        "revalidation must fail instead of silently passing when the CAS object is gone"
    );
    assert_eq!(
        c.request(
            "memory.revalidate",
            json!({ "memoryId": reverified["memoryId"] })
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    ObjectStore::new(&root)
        .put_bytes(report.as_bytes())
        .unwrap();
    let restored = c
        .request(
            "memory.revalidate",
            json!({ "memoryId": reverified["memoryId"] }),
        )
        .unwrap();
    assert_eq!(restored["status"], "verified");
    assert_eq!(
        memory_get(&c, json!({ "memoryId": reverified["memoryId"] }))["revalidationCount"]
            .as_i64()
            .unwrap(),
        1
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}

#[test]
fn unsafe_edits_are_refused_and_revocation_reaches_every_copy() {
    let t = TestRoot::new("memory-e2e-edits");
    let root = runtime_root(&t);
    let project = t.path.join("project-gamma");
    std::fs::create_dir_all(&project).unwrap();
    let srv = start(&t);
    let c = Client::connect_local(&root).unwrap();

    let swarm = create_swarm(&c, "release safety", Some(&project));
    let member = add_member(&c, &swarm, "ana", "code");
    let task = create_task(&c, &swarm, "Harden the release gate", "code");
    let lease = take_lease(&c, &task);
    let report = "# Release gate\n- integration suite green on 2026-12-27\n";
    let (deliverable, digest) = publish_report(&c, &task, &lease, report);
    assert_eq!(digest, sha256_hex(report.as_bytes()));
    assert_eq!(
        ObjectStore::new(&root).read_verified(&digest).unwrap(),
        report.as_bytes(),
        "the deliverable's digest must still prove the stored bytes"
    );
    c.request(
        "secret.register",
        json!({"name": "ACME_DB_PASSWORD", "source": "environment", "swarmId": swarm}),
    )
    .unwrap();

    let captured = c
        .request(
            "memory.capture",
            json!({
                "layer": "swarm",
                "swarmId": swarm,
                "key": "gate.integration-green",
                "title": "Integration gate",
                "body": "the integration suite must be green before release",
                "kind": "decision",
            }),
        )
        .unwrap();
    let entry = captured["memoryId"].as_str().unwrap().to_string();
    c.request(
        "memory.verify",
        json!({"memoryId": entry, "evidence": [{"kind": "deliverable", "deliverableId": deliverable}]}),
    )
    .unwrap();
    let promoted = c
        .request(
            "memory.promote",
            json!({"memoryId": entry, "targetLayer": "project"}),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    let dependent = c
        .request(
            "memory.capture",
            json!({
                "layer": "swarm",
                "swarmId": swarm,
                "key": "gate.rollback-plan",
                "title": "Rollback plan",
                "body": "roll back by redeploying the previous tag",
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "memory.verify",
        json!({"memoryId": &dependent, "evidence": [{"kind": "deliverable", "deliverableId": deliverable}]}),
    )
    .unwrap();
    c.request(
        "memory.depend",
        json!({"memoryId": &dependent, "dependsOnId": &promoted}),
    )
    .unwrap();

    // 1. Re-wording the verified claim without new evidence cannot keep its standing.
    let edited = c
        .request(
            "memory.edit",
            json!({"memoryId": entry, "body": "the unit suite must be green before release", "updatedBy": "user"}),
        )
        .unwrap();
    assert_eq!(edited["version"], 2);
    assert_eq!(edited["status"], "hypothesis");
    let corrected = memory_get(&c, json!({ "memoryId": edited["memoryId"] }));
    assert!(corrected["evidence"].as_array().unwrap().is_empty());
    assert!(corrected["confidence"].as_f64().unwrap() < 0.75);
    // Only one live row per key, and it is the unverified correction.
    let live = memory_get(
        &c,
        json!({"layer": "swarm", "swarmId": swarm, "key": "gate.integration-green"}),
    );
    assert_eq!(live["memoryId"], edited["memoryId"]);
    assert_eq!(live["status"], "hypothesis");
    // Nothing in this swarm is verified any more: the corrected claim fell back to a
    // hypothesis and the entry that depended on it lost its standing through the promoted
    // copy it was derived from.
    let verified_now = c
        .request(
            "memory.list",
            json!({"swarmId": swarm, "status": "verified"}),
        )
        .unwrap();
    assert_eq!(
        verified_now["total"].as_i64().unwrap(),
        0,
        "a re-worded claim must not leave verified knowledge behind"
    );
    let stale_now = c
        .request("memory.list", json!({"swarmId": swarm, "status": "stale"}))
        .unwrap();
    assert_eq!(ids(&stale_now["entries"]), vec![dependent.clone()]);
    // The old proof stays readable on the superseded version, never on the new one.
    let history = c
        .request(
            "memory.history",
            json!({"layer": "swarm", "swarmId": swarm, "key": "gate.integration-green"}),
        )
        .unwrap();
    assert_eq!(history["entries"].as_array().unwrap().len(), 2);
    assert_eq!(
        memory_get(&c, json!({ "memoryId": entry }))["status"],
        "superseded"
    );
    assert_eq!(
        memory_get(&c, json!({ "memoryId": entry }))["evidence"][0]["verified"],
        json!(true)
    );
    // Neither promotion nor verification is possible on the re-worded claim now.
    assert_eq!(
        c.request(
            "memory.promote",
            json!({"memoryId": edited["memoryId"], "targetLayer": "project"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    // A second capture under the same key cannot quietly plant a rival live row either.
    let rival = c
        .request(
            "memory.capture",
            json!({
                "layer": "swarm",
                "swarmId": swarm,
                "key": "gate.integration-green",
                "title": "Integration gate",
                "body": "a different claim under the same key",
            }),
        )
        .unwrap_err();
    assert_eq!(rival.code, ErrorCode::Conflict);
    assert!(rival.message.contains("use memory.edit"), "{rival}");

    // 2. The invalidation reached the promoted copy and what was built on it.
    let copy = memory_get(&c, json!({ "memoryId": &promoted }));
    assert_eq!(copy["status"], "stale");
    assert_eq!(copy["priorStatus"], "promoted");
    assert_eq!(
        memory_get(&c, json!({ "memoryId": &dependent }))["status"],
        "stale"
    );
    assert_eq!(
        c.request("memory.revalidate", json!({ "memoryId": &promoted }))
            .unwrap_err()
            .code,
        ErrorCode::Conflict,
        "a copy may not restore itself while its source is unverified"
    );
    // The project copy itself has no swarm index (its row is unscoped), so its own
    // `memory.stale` event is not in this swarm's trail. What is verifiable from here is
    // that the invalidation chained through it: the dependent went stale *because of* the
    // copy, and the copy is stale (asserted above).
    let audit = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm, "kind": "memory.stale", "limit": 50 }),
        )
        .unwrap();
    let dependent_event = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["payload"]["memoryId"] == json!(&dependent))
        .expect("the entry built on the promoted copy must be invalidated in the audit log");
    assert_eq!(
        dependent_event["payload"]["reason"],
        "dependency_superseded"
    );
    assert_eq!(dependent_event["payload"]["dueTo"], json!(&promoted));

    // 3. Fresh evidence repairs the source; re-promoting replaces the stale copy.
    let repaired = c
        .request(
            "memory.verify",
            json!({"memoryId": edited["memoryId"], "evidence": [{"kind": "deliverable", "deliverableId": deliverable}]}),
        )
        .unwrap();
    assert_eq!(repaired["status"], "verified");
    let promoted_again = c
        .request(
            "memory.promote",
            json!({"memoryId": edited["memoryId"], "targetLayer": "project"}),
        )
        .unwrap();
    assert_eq!(promoted_again["status"], "promoted");
    assert_ne!(promoted_again["memoryId"], json!(&promoted));
    assert_eq!(
        memory_get(&c, json!({ "memoryId": &promoted }))["status"],
        "superseded"
    );

    // 4. A global entry cannot be re-identified through an edit.
    let global = c
        .request(
            "memory.capture",
            json!({
                "layer": "global",
                "key": "lesson.release-gate",
                "title": "Gate before release",
                "body": "run the integration suite before promoting a tag",
                "deidentified": true,
            }),
        )
        .unwrap()["memoryId"]
        .as_str()
        .unwrap()
        .to_string();
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "body",
            project.to_str().unwrap().to_string(),
            "project_path",
        ),
        (
            "body",
            "read ACME_DB_PASSWORD from the broker".to_string(),
            "secret_reference",
        ),
        ("title", format!("notes by {member}"), "member_identity"),
    ];
    for (field, value, issue) in cases {
        let err = c
            .request("memory.edit", json!({"memoryId": global, field: value}))
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Conflict,
            "global edit via {field} must be screened"
        );
        assert_eq!(err.details["issues"], json!([issue]));
        assert!(
            !format!("{err:?}").contains(&value[..value.len().min(8)]),
            "the refusal must not echo the rejected content"
        );
    }
    let untouched = memory_get(&c, json!({ "memoryId": global }));
    assert_eq!(untouched["version"], 1);
    assert_eq!(
        untouched["body"],
        "run the integration suite before promoting a tag"
    );

    // 5. Terminal rows are frozen: no edit, no verify, no double revoke.
    let revoked = c
        .request(
            "memory.revoke",
            json!({"memoryId": global, "reason": "superseded by policy"}),
        )
        .unwrap();
    assert_eq!(revoked["status"], "revoked");
    assert_eq!(
        c.request(
            "memory.revoke",
            json!({"memoryId": global, "reason": "again"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    for method in ["memory.edit", "memory.verify", "memory.confirm"] {
        assert_eq!(
            c.request(
                method,
                json!({"memoryId": global, "body": "x", "reason": "x"})
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict,
            "{method} must not resurrect a revoked entry"
        );
    }
    assert!(!ids(&c
        .request("memory.context", json!({ "swarmId": swarm }))
        .unwrap()["entries"])
    .contains(&global));
    // Deleting what others depend on invalidates them and removes the row.
    c.request(
        "memory.delete",
        json!({ "memoryId": promoted_again["memoryId"] }),
    )
    .unwrap();
    assert_eq!(
        c.request(
            "memory.get",
            json!({ "memoryId": promoted_again["memoryId"] })
        )
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        memory_get(&c, json!({ "memoryId": &dependent }))["status"],
        "stale"
    );

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
