//! Real forced-command process and authenticated local IPC, independent of SSH provisioning.
mod common;
use common::TestRoot;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
};
use tango_swarm::{
    client::Client,
    config::SwarmConfig,
    lifecycle::{RunningServer, ServerOptions},
    objects::{sha256_hex, ObjectStore},
    paths::SwarmRoot,
};
struct Gateway {
    child: Child,
    reader: BufReader<ChildStdout>,
    session: Value,
}
impl Gateway {
    fn new(root: &SwarmRoot, node: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tango-swarm-runtime"))
            .arg("remote-gateway")
            .arg("--root")
            .arg(root.path())
            .args(["--node", node])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut g = Self {
            child,
            reader,
            session: Value::Null,
        };
        let v=g.ok("remote.connect",json!({"nodeId":"wrong","capabilities":["study"],"protocolVersion":1,"sandboxEnforced":true,"cpuCores":1,"maxConcurrency":1}));
        assert_eq!(v["nodeId"], node);
        g.session = v["sessionId"].clone();
        assert!(g.session.is_string());
        g
    }
    fn call(&mut self, m: &str, mut p: Value) -> Value {
        if !self.session.is_null() {
            p["sessionId"] = self.session.clone();
        }
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"id":1,"method":m,"params":p})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        assert!(self.reader.read_line(&mut line).unwrap() > 0, "EOF: {m}");
        serde_json::from_str(&line).unwrap()
    }
    fn ok(&mut self, m: &str, p: Value) -> Value {
        let v = self.call(m, p);
        assert_eq!(v["ok"], true, "{m}: {v}");
        v["result"].clone()
    }
    fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn start(root: &SwarmRoot) -> (RunningServer, Client) {
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    (srv, Client::connect_local(root).unwrap())
}
fn stop(srv: RunningServer, c: Client) {
    c.request("runtime.shutdown", json!({"graceMs":500}))
        .unwrap();
    drop(c);
    srv.wait().unwrap();
}
fn setup(root: &SwarmRoot, c: &Client) -> (Gateway, Value) {
    c.request("node.admit",json!({"identity":"alpha","capabilities":["study"],"cpuCores":1,"maxConcurrency":1,"maxReservedCny":6,"maxLeaseCny":2,"requireConfined":true})).unwrap();
    let g = Gateway::new(root, "alpha");
    let s=c.request("swarm.create",json!({"goal":"study","mode":"research","autoPlan":false,"autoTeam":false,"budgetCny":10,"autonomy":"guarded"})).unwrap()["swarmId"].clone();
    c.request("member.add",json!({"swarmId":s,"role":"implementer","name":"one","nodeId":"alpha","capabilities":["study"]})).unwrap();
    (g, s)
}
fn proof(a: &Value) -> Value {
    json!({"leaseId":a["leaseId"],"fencingToken":a["fencingToken"]})
}
#[test]
fn gateway_publishes_reviewed_bytes_and_passes_verified_dependency() {
    let dir = TestRoot::new("gate");
    let root = SwarmRoot::at(&dir.path);
    let (srv, c) = start(&root);
    let (mut g, s) = setup(&root, &c);
    let t = c
        .request(
            "task.create",
            json!({"swarmId":s,"title":"source","risk":"medium","requiredCapabilities":["study"]}),
        )
        .unwrap()["taskId"]
        .clone();
    let a = g.ok("remote.claim", json!({"swarmId":s}))["assignment"].clone();
    assert_eq!(a["taskId"], t);
    assert!(a.get("projectRoot").is_none());
    assert_eq!(
        g.ok("remote.heartbeat", proof(&a))["renewed"][0]["leaseId"],
        a["leaseId"]
    );
    let mut p = proof(&a);
    p["digest"] = json!("a".repeat(64));
    assert_eq!(g.call("remote.finish", p)["ok"], false);
    let text = "research evidence\n";
    let digest = sha256_hex(text.as_bytes());
    let mut p = proof(&a);
    p["reportText"] = json!(text);
    let done = g.ok("remote.finish", p);
    g.close();
    assert_eq!(done["status"], "review");
    assert_eq!(done["digest"], digest);
    assert_eq!(
        ObjectStore::new(&root).read_verified(&digest).unwrap(),
        text.as_bytes()
    );
    let r = c
        .request(
            "member.add",
            json!({"swarmId":s,"role":"reviewer","name":"review","capabilities":["review"]}),
        )
        .unwrap()["memberId"]
        .clone();
    let check = if cfg!(windows) {
        "findstr /C:\"research evidence\" report.md"
    } else {
        "grep -Fx 'research evidence' report.md"
    };
    let review = Command::new(env!("CARGO_BIN_EXE_tango-swarm-runtime"))
        .args(["worker", "review", "--root"])
        .arg(root.path())
        .args([
            "--swarm",
            s.as_str().unwrap(),
            "--member",
            r.as_str().unwrap(),
            "--command",
            check,
        ])
        .output()
        .unwrap();
    assert!(review.status.success(), "{review:?}");
    let result: Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(result["taskId"], t);
    assert_eq!(result["approved"], true, "{result}");
    assert_eq!(result["status"], "completed");
    let next=c.request("task.create",json!({"swarmId":s,"title":"consumer","risk":"low","requiredCapabilities":["study"],"dependsOn":[t]})).unwrap()["taskId"].clone();
    let mut g = Gateway::new(&root, "alpha");
    let a = g.ok("remote.claim", json!({}))["assignment"].clone();
    assert_eq!(a["taskId"], next);
    assert_eq!(
        a["inputs"],
        json!([{"taskId":t,"digest":digest,"reportText":text}])
    );
    let mut p = proof(&a);
    p["reportText"] = json!("consumer");
    assert_eq!(g.ok("remote.finish", p)["status"], "completed");
    g.close();
    stop(srv, c);
}
#[test]
fn restart_rejects_previous_gateway_and_releases_reservations() {
    let dir = TestRoot::new("gate-restart");
    let root = SwarmRoot::at(&dir.path);
    let (srv, c) = start(&root);
    let (mut g, s) = setup(&root, &c);
    c.request(
        "task.create",
        json!({"swarmId":s,"title":"retry","requiredCapabilities":["study"]}),
    )
    .unwrap();
    let a = g.ok("remote.claim", json!({"swarmId":s}))["assignment"].clone();
    assert_eq!(a["attempt"], 1);
    let old = g.session.clone();
    stop(srv, c);
    drop(g);
    let (srv, c) = start(&root);
    assert!(c
        .request(
            "remote.heartbeat",
            json!({"nodeId":"alpha","sessionId":old})
        )
        .is_err());
    assert_eq!(
        c.request("node.capacity", json!({"nodeId":"alpha"}))
            .unwrap()["held"]["claims"],
        0
    );
    let mut g = Gateway::new(&root, "alpha");
    let b = g.ok("remote.claim", json!({"swarmId":s}))["assignment"].clone();
    assert_eq!(b["attempt"], 2);
    assert_ne!(b["leaseId"], a["leaseId"]);
    assert_eq!(g.call("remote.fail", proof(&a))["ok"], false);
    g.ok("remote.disconnect", json!({}));
    g.close();
    stop(srv, c);
}
