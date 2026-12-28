//! Deterministic domain tests using a migrated store, real scheduling and an injected clock.
mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::{
    collab,
    config::RiskPolicy,
    events::Actor,
    paths::SwarmRoot,
    protocol::{ErrorCode, RpcError},
    remote,
    store::{migrations::SCHEMA_VERSION_LATEST, Store},
    StoreError,
};

struct Harness {
    store: Store,
    root: SwarmRoot,
    _dir: TestRoot,
    now: i64,
    session: Value,
    swarm: Value,
}
impl Harness {
    fn new() -> Self {
        let dir = TestRoot::new("remote");
        let root = SwarmRoot::at(&dir.path);
        root.ensure_dirs().unwrap();
        let mut store = Store::open(&root.db_path(), SCHEMA_VERSION_LATEST).unwrap();
        store.migrate().unwrap();
        let mut h = Self {
            store,
            root,
            _dir: dir,
            now: 1_700_000_000_000,
            session: Value::Null,
            swarm: Value::Null,
        };
        h.swarm = h.ok("swarm.create",json!({"goal":"study","mode":"research","autoTeam":false,"autoPlan":false,"autonomy":"guarded","budgetCny":5,"maxConcurrency":4,"maxAttempts":3}))["swarmId"].clone();
        h
    }
    fn call(&mut self, m: &str, mut p: Value) -> Result<Value, RpcError> {
        if m.starts_with("remote.") {
            if p["nodeId"].is_null() {
                p["nodeId"] = json!("alpha");
            }
            if m != "remote.connect" && p["sessionId"].is_null() {
                p["sessionId"] = self.session.clone();
            }
        }
        if matches!(
            m,
            "task.create" | "task.dispatch" | "member.add" | "remote.claim"
        ) {
            p["swarmId"] = self.swarm.clone();
        }
        let mut domain = None;
        let now = self.now;
        let root = &self.root;
        self.store
            .write_tx(Actor::runtime(), now, |tx| {
                let policy = RiskPolicy::default();
                let handler = if remote::is_write_method(m) || m.starts_with("remote.") {
                    remote::handle
                } else {
                    collab::handle
                };
                handler(tx, root, m, &p, now, &policy).map_err(|e| {
                    domain = Some(e);
                    StoreError::Invalid(m.to_string())
                })
            })
            .map_err(|e| domain.unwrap_or_else(|| panic!("{m}: {e}")))
    }
    fn ok(&mut self, m: &str, p: Value) -> Value {
        self.call(m, p).unwrap_or_else(|e| panic!("{m}: {e:?}"))
    }
    fn denied(&mut self, m: &str, p: Value, code: ErrorCode) {
        let e = self.call(m, p).unwrap_err();
        assert_eq!(e.code, code, "{m}: {e:?}");
    }
    fn admit(&mut self, cap: f64) {
        self.ok("node.admit",json!({"identity":"alpha","capabilities":["study"],"maxConcurrency":2,"cpuCores":2,"memoryMb":1024,"gpuCount":1,"maxReservedCny":cap,"maxLeaseCny":cap.min(3.0),"requireConfined":true}));
    }
    fn connect(&mut self) -> Value {
        let result=self.ok("remote.connect",json!({"protocolVersion":1,"sandboxEnforced":true,"capabilities":["study"],"cpuCores":16,"maxConcurrency":8,"memoryMb":8192,"gpuCount":4,"timeoutMs":90000,"leaseTtlMs":45000}));
        self.session = result["sessionId"].clone();
        assert!(self.session.is_string());
        result
    }
    fn member(&mut self, name: &str) -> Value {
        self.ok(
            "member.add",
            json!({"nodeId":"alpha","name":name,"role":"implementer","capabilities":["study"]}),
        )["memberId"]
            .clone()
    }
    fn task(&mut self, title: &str) -> Value {
        self.ok(
            "task.create",
            json!({"title":title,"requiredCapabilities":["study"]}),
        )["taskId"]
            .clone()
    }
    fn setup() -> Self {
        let mut h = Self::new();
        h.admit(6.0);
        h.connect();
        h.member("one");
        h
    }
    fn claim(&mut self, task: &Value) -> Value {
        let v = self.ok("remote.claim", json!({"taskId":task}));
        assert_eq!(v["claimed"], true, "{v}");
        assert_eq!(v["assignment"]["taskId"], *task);
        v
    }
    fn capacity(&self) -> Value {
        remote::query(
            self.store.connection(),
            "node.capacity",
            &json!({"nodeId":"alpha"}),
        )
        .unwrap()
    }
    fn count(&self, sql: &str) -> i64 {
        self.store
            .connection()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
    fn sweep(&mut self) {
        let now = self.now;
        self.store
            .write_tx(Actor::runtime(), now, |tx| {
                let mut events = vec![];
                let n = remote::sweep_remote_nodes(tx, now, &mut events).unwrap();
                Ok((n, events))
            })
            .unwrap();
    }
}
#[test]
fn registration_requires_a_pinned_admission_and_cannot_widen_itself() {
    let mut h = Harness::new();
    h.denied(
        "remote.connect",
        json!({"protocolVersion":1}),
        ErrorCode::Forbidden,
    );
    h.admit(6.0);
    h.denied(
        "remote.connect",
        json!({"protocolVersion":2}),
        ErrorCode::InvalidRequest,
    );
    h.denied(
        "remote.connect",
        json!({"protocolVersion":1,"sandboxEnforced":false}),
        ErrorCode::Forbidden,
    );
    h.denied(
        "remote.connect",
        json!({"protocolVersion":1,"sandboxEnforced":true,"capabilities":["deploy"]}),
        ErrorCode::Forbidden,
    );
    assert_eq!(h.count("SELECT COUNT(*) FROM remote_nodes"), 0);
    let c = h.connect();
    let e = &c["effective"];
    assert_eq!(e["cpuCores"], 2);
    assert_eq!(e["memoryMb"], 1024);
    assert_eq!(e["maxConcurrency"], 2);
    assert_eq!(e["gpuCount"], 1);
    assert_eq!(e["maxReservedCny"], 6.0);
    assert_eq!(e["maxLeaseCny"], 3.0);
    let list = remote::query(h.store.connection(), "node.list", &json!({})).unwrap();
    assert_eq!(list["count"], 1);
    assert!(!list.to_string().contains(h.session.as_str().unwrap()));
    assert_eq!(h.count("SELECT COUNT(*) FROM events WHERE kind='node.registered' AND json_extract(payload_json,'$.sessionId') IS NOT NULL"),0);
}
#[test]
fn a_channel_cannot_act_as_another_node_or_set_its_own_status() {
    let mut h = Harness::setup();
    h.denied(
        "remote.heartbeat",
        json!({"gatewayEvidence":{"identity":"other","sessionId":"x","generation":99}}),
        ErrorCode::Forbidden,
    );
    let v = h.ok(
        "remote.heartbeat",
        json!({"identity":"other","status":"offline","maxReservedCny":9999,"renew":false}),
    );
    assert_eq!(v["nodeId"], "alpha");
    assert_eq!(v["status"], "online");
    assert_eq!(h.capacity()["budget"]["capCny"], 6.0);
    h.ok("node.suspend", json!({"nodeId":"alpha"}));
    h.denied(
        "remote.connect",
        json!({"protocolVersion":1,"sandboxEnforced":true}),
        ErrorCode::Conflict,
    );
}
#[test]
fn connect_rotates_the_session_and_fences_the_previous_one() {
    let mut h = Harness::setup();
    let t = h.task("draft");
    let first = h.claim(&t);
    let stale = h.session.clone();
    assert_eq!(h.connect()["generation"], 2);
    assert_ne!(h.session, stale);
    assert_eq!(
        h.count("SELECT COUNT(*) FROM task_leases WHERE status='active'"),
        0
    );
    assert_eq!(
        h.count("SELECT COUNT(*) FROM events WHERE kind='node.lease.fenced'"),
        1
    );
    assert_eq!(h.capacity()["held"]["claims"], 0);
    for m in ["remote.disconnect", "remote.heartbeat"] {
        h.denied(m, json!({"sessionId":stale}), ErrorCode::Conflict);
    }
    let second = h.claim(&t);
    assert_eq!(second["attempt"], 2);
    assert!(second["fencingToken"].as_i64() > first["fencingToken"].as_i64());
    h.denied(
        "remote.finish",
        json!({"leaseId":first["leaseId"],"fencingToken":first["fencingToken"],"reportText":"old"}),
        ErrorCode::Conflict,
    );
}
#[test]
fn a_claim_passes_the_same_capability_directory_tool_and_sandbox_gates() {
    let mut h = Harness::setup();
    for (field, requirement, reason) in [
        ("requiredCapabilities", "deploy", "capabilities"),
        ("requiredDirs", "/etc/ssl", "directory"),
        ("requiredTools", "docker", "tool"),
    ] {
        let task = h.ok("task.create", json!({"title":reason,(field):[requirement]}));
        let v = h.ok("remote.claim", json!({"taskId":task["taskId"]}));
        assert_eq!(v["claimed"], false);
        assert!(
            v["reasons"][0]["reason"].as_str().unwrap().contains(reason),
            "{v}"
        );
    }
    assert_eq!(h.capacity()["held"]["claims"], 0);
}
#[test]
fn git_workspace_tasks_are_not_remote_capable() {
    let mut h = Harness::setup();
    let task = h.task("git");
    h.store
        .connection()
        .execute(
            "UPDATE tasks SET workspace_kind='git' WHERE id=?1",
            [task.as_str().unwrap()],
        )
        .unwrap();
    let v = h.ok("remote.claim", json!({"taskId":task}));
    assert_eq!(v["claimed"], false);
    assert!(v["reasons"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("not remote-capable"));
}
#[test]
fn local_dispatch_never_takes_a_node_bound_member_and_both_paths_serialise() {
    let mut h = Harness::setup();
    let t = h.task("draft");
    h.ok("task.dispatch", json!({}));
    assert_eq!(h.count("SELECT COUNT(*) FROM task_leases"), 0);
    let c = h.claim(&t);
    h.ok("task.dispatch", json!({}));
    assert_eq!(h.ok("remote.claim", json!({"taskId":t}))["claimed"], false);
    assert_eq!(h.count("SELECT COUNT(*) FROM task_leases"), 1);
    let mut p = json!({"leaseId":c["leaseId"],"fencingToken":-1});
    h.denied("remote.renew", p.clone(), ErrorCode::NotFound);
    h.denied(
        "remote.heartbeat",
        json!({"leaseId":c["leaseId"],"fencingToken":-1}),
        ErrorCode::Conflict,
    );
    p["fencingToken"] = c["fencingToken"].clone();
    h.now += 5000;
    let renewed = h.ok("remote.heartbeat", p);
    assert!(
        renewed["renewed"][0]["expiresAtMs"].as_i64() > c["expiresAtMs"].as_i64(),
        "{renewed}"
    );
    assert_eq!(
        h.count("SELECT COUNT(*) FROM events WHERE kind='lease.renewed'"),
        1
    );
}
#[test]
fn claims_reserve_capacity_and_the_node_budget_cap_and_stop_over_committing() {
    let mut h = Harness::setup();
    let member = h.member("two");
    h.member("three");
    let a = h.task("a");
    let b = h.task("b");
    let c = h.task("c");
    let first = h.ok(
        "remote.claim",
        json!({"taskId":a,"memberId":member,"reserveCny":2.5,"memoryMb":800,"gpu":1}),
    );
    assert_eq!(first["assignment"]["memberId"], member);
    assert_eq!(first["reservedCny"], 2.5);
    assert_eq!(
        h.ok("remote.claim", json!({"taskId":b,"memoryMb":225}))["claimed"],
        false
    );
    assert_eq!(
        h.ok("remote.claim", json!({"taskId":b,"gpu":1}))["claimed"],
        false
    );
    let second = h.claim(&b);
    assert_eq!(second["reservedCny"], 2.5);
    h.denied("remote.claim", json!({}), ErrorCode::Conflict);
    let cap = h.capacity();
    assert_eq!(cap["held"]["claims"], 2);
    assert_eq!(cap["held"]["reservedCny"], 5.0);
    assert_eq!(cap["free"]["budgetCny"], 1.0);
    assert_eq!(cap["free"]["slots"], 0);
    h.ok("remote.finish",json!({"leaseId":second["leaseId"],"fencingToken":second["fencingToken"],"reportText":"done"}));
    assert_eq!(h.capacity()["held"]["claims"], 1);
    assert_eq!(h.claim(&c)["attempt"], 1);
}
#[test]
fn a_node_with_no_spend_authority_claims_nothing() {
    let mut h = Harness::new();
    h.admit(0.0);
    h.connect();
    h.member("one");
    h.task("draft");
    h.denied("remote.claim", json!({}), ErrorCode::Conflict);
    assert_eq!(h.capacity()["held"]["claims"], 0);
}
#[test]
fn a_tightened_admission_clamps_the_node_and_stops_its_claims() {
    let mut h = Harness::setup();
    h.task("draft");
    h.admit(0.0);
    h.denied("remote.claim", json!({}), ErrorCode::Conflict);
    assert_eq!(h.capacity()["budget"]["capCny"], 0.0);
    assert_eq!(
        h.count("SELECT COUNT(*) FROM events WHERE kind='node.clamped'"),
        1
    );
}
#[test]
fn node_budget_spend_query_errors_are_not_treated_as_zero() {
    let mut h = Harness::setup();
    let task = h.task("fail closed");
    assert_eq!(h.capacity()["budget"]["spentCny"], 0.0);
    for (unit, amount) in [(Some("CNY"), 1.25), (Some("tokens"), 400.0), (None, 30.0)] {
        h.store
            .connection()
            .execute(
                "INSERT INTO resource_usage(swarm_id,member_id,kind,amount,unit,at_ms) \
             SELECT swarm_id,id,'model',?1,?2,0 FROM swarm_members WHERE node_id='alpha'",
                rusqlite::params![amount, unit],
            )
            .unwrap();
    }
    assert_eq!(h.capacity()["budget"]["spentCny"], 1.25);
    assert_eq!(h.capacity()["free"]["budgetCny"], 4.75);
    h.store
        .connection()
        .execute_batch("DROP TABLE resource_usage")
        .unwrap();
    h.denied("remote.claim", json!({"taskId":task}), ErrorCode::Internal);
    assert_eq!(h.count("SELECT COUNT(*) FROM remote_reservations"), 0);
    assert_eq!(h.count("SELECT COUNT(*) FROM task_leases"), 0);
    assert_eq!(
        remote::node_spent_cny(h.store.connection(), "alpha")
            .unwrap_err()
            .code,
        ErrorCode::Internal
    );
}

#[test]
fn timeout_releases_capacity_and_permits_a_new_attempt() {
    let mut h = Harness::setup();
    let t = h.task("draft");
    h.claim(&t);
    h.now += 90001;
    h.sweep();
    assert_eq!(h.capacity()["status"], "stale");
    assert_eq!(h.capacity()["held"]["claims"], 0);
    h.connect();
    assert_eq!(h.claim(&t)["attempt"], 2);
}
