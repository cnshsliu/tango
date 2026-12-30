mod common;
mod hq_runtime;
use common::TestRoot;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

struct HttpResponse {
    status: u16,
    headers: String,
    body: String,
}

fn http(port: u16, raw: &str) -> HttpResponse {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    HttpResponse {
        status,
        headers: head.to_string(),
        body: body.to_string(),
    }
}

fn post_rpc(port: u16, cookie: &str, origin: Option<&str>, csrf: bool, method: &str, params: Value) -> HttpResponse {
    let body = json!({ "method": method, "params": params }).to_string();
    let mut request = format!(
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if csrf {
        request.push_str("X-Tango-Dashboard: 1\r\n");
    }
    if let Some(origin) = origin {
        request.push_str(&format!("Origin: {origin}\r\n"));
    }
    request.push_str(&format!("Connection: close\r\n\r\n{body}"));
    http(port, &request)
}

#[test]
fn dashboard_requires_token_rejects_cross_origin_and_proxies_engine_rpc() {
    let t = TestRoot::new("dash-auth");
    let root = SwarmRoot::at(&t.path);
    let port = free_port();
    let mut cfg = SwarmConfig::default();
    cfg.dashboard_port = port;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let token = std::fs::read_to_string(root.auth_token())
        .unwrap()
        .trim()
        .to_string();
    let c = Client::connect_local(&root).unwrap();

    // Unauthenticated page and API are rejected.
    let res = http(port, "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(res.status, 401, "{}", res.body);
    let res = http(
        port,
        &format!("GET /?token=deadbeef HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(res.status, 401);

    // Embed shell is static HTML only: loadable without auth for the Tauri iframe, API stays
    // protected, and framing is limited to self + Tauri origins.
    let res = http(port, "GET /embed HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(res.status, 200);
    assert!(res.body.contains("embedToken"));
    assert!(res.body.contains("Tango Swarm Command Center"));
    assert!(res.headers.contains("frame-ancestors 'self' tauri:"));
    assert!(!res.headers.contains("X-Frame-Options: DENY"));
    let res = http(port, "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(res.status, 401, "embed must not expose the API");
    let body = json!({ "method": "swarm.list", "params": {} }).to_string();
    let res = http(
        port,
        &format!(
            "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nX-Tango-Dashboard: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert_eq!(res.status, 200);
    let payload: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(payload["ok"], true);

    // Query token bootstraps an HttpOnly SameSite=Strict cookie and redirects.
    let res = http(
        port,
        &format!("GET /?token={token} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(res.status, 302);
    assert!(res.headers.contains(&format!("tango_swarm_token={token}")));
    assert!(res.headers.contains("HttpOnly"));
    assert!(res.headers.contains("SameSite=Strict"));
    let cookie = format!("tango_swarm_token={token}");

    let res = http(
        port,
        &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(res.status, 200);
    assert!(res.body.contains("Tango Swarm Command Center"));
    for view in [
        "Overview",
        "Teams",
        "Tasks",
        "Activity",
        "Deliverables",
        "Resources",
        "Approvals",
    ] {
        assert!(res.body.contains(view), "dashboard missing view {view}");
    }
    for feature in [
        "team-hierarchy",
        "task-graph",
        "criticalPath",
        "task-detail",
        "member-detail",
        "data-owner-chat",
        "owner-desk",
        "owner-meeting",
        "confirm(`Approve",
        "confirm(`Deny",
        "message-table",
        "handoff-table",
        "budget-adjust-btn",
        "concurrency-adjust-btn",
        "detail-dialog",
    ] {
        assert!(res.body.contains(feature), "dashboard missing feature {feature}");
    }

    for marker in ["Tango HQ", "data-teleport", "Teleport to office"] {
        assert!(res.body.contains(marker), "missing {marker}");
    }
    for path in ["/hq", "/hq/ceo", "/hq/swarm/sw-1/agent/m-1", "/hq/swarm/sw-1/board", "/hq/swarm/sw-1/task/t-1"] {
        let res = http(port, &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"));
        assert_eq!(res.status, 200, "static HQ shell {path}");
        assert!(res.body.contains("Tango HQ") && res.body.contains("/hq.js") && !res.body.contains(&token));
    }
    let js = http(port, "GET /hq.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert!(js.headers.contains("javascript") && js.body.contains("/hq-data.js"));
    assert!(js.body.contains("/owner.js") && js.body.contains("人工工位") && js.body.contains("会议桌"));
    assert!(js.body.contains("/hq-console.js") && js.body.contains("KeyC"));
    let console = http(port, "GET /hq-console.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert!(console.headers.contains("javascript") && !console.body.contains(&token));
    assert!(console.body.contains("swarm.define") && console.body.contains("resource.status"));
    let owner = http(port, "GET /owner.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert!(owner.headers.contains("javascript") && !owner.body.contains(&token));
    for method in ["message.direct", "message.discuss", "task.humanTakeover", "task.handback"] {
        assert!(owner.body.contains(method));
    }
    let engine = http(port, "GET /hq-engine.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(engine.status, 200);
    assert!(engine.headers.contains("Content-Encoding: gzip"));
    let bytes = include_bytes!("../../vendor/hq-engine.js.gz");
    assert_eq!(engine.body, String::from_utf8_lossy(bytes));
    let embedded = http(port, &format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tango_swarm_token=stale\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"));
    assert_eq!(embedded.status, 200);
    assert_eq!(http(port, "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").status, 401);

    // CSRF header is required for state-changing RPC proxy requests.
    let res = post_rpc(port, &cookie, None, false, "swarm.list", json!({}));
    assert_eq!(res.status, 403);
    // Cross-origin browser requests are rejected.
    let res = post_rpc(
        port,
        &cookie,
        Some("http://evil.example"),
        true,
        "swarm.list",
        json!({}),
    );
    assert_eq!(res.status, 403);

    // Create a swarm over the normal protocol, then observe it through dashboard RPC.
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "dashboard-visible goal", "autonomy": "guarded", "budgetCny": 12 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let res = post_rpc(port, &cookie, None, true, "swarm.list", json!({}));
    assert_eq!(res.status, 200);
    let payload: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["result"]["swarms"][0]["swarmId"], swarm_id);

    // Mutation through dashboard: create a high-risk action + approval, then approve it.
    let res = post_rpc(
        port,
        &cookie,
        None,
        true,
        "action.begin",
        json!({
            "swarmId": swarm_id,
            "actor": "dashboard-test",
            "actionKind": "deploy.production",
            "risk": "high_risk",
            "idempotencyKey": "dash-deploy-1",
        }),
    );
    let payload: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(payload["ok"], true, "{payload}");
    let approval_id = payload["result"]["approvalId"].as_str().unwrap().to_string();
    let res = post_rpc(
        port,
        &cookie,
        None,
        true,
        "approval.list",
        json!({ "swarmId": swarm_id }),
    );
    let payload: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(payload["result"]["approvals"][0]["status"], "pending");
    let res = post_rpc(
        port,
        &cookie,
        None,
        true,
        "approval.decide",
        json!({
            "approvalId": approval_id,
            "approved": true,
            "decidedBy": "dashboard-user",
            "reason": "approved via command center",
        }),
    );
    let payload: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(payload["ok"], true, "{payload}");
    assert_eq!(payload["result"]["status"], "approved");
    let audit = c
        .request("audit.query", json!({"swarmId": swarm_id, "limit": 500}))
        .unwrap();
    let decided = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "approval.decided")
        .expect("dashboard action must be audited");
    assert_eq!(decided["payload"]["decidedBy"], "dashboard-user");

    let paused = post_rpc(port, &cookie, None, true, "swarm.pause", json!({
        "swarmId":swarm_id,"source":"spoofed","requestedBy":"other","reason":"maintenance"
    }));
    assert_eq!(serde_json::from_str::<Value>(&paused.body).unwrap()["ok"],true);
    let detail = c.request("swarm.get",json!({"swarmId":swarm_id})).unwrap();
    let audit = &detail["swarm"]["pauseDetail"];
    assert_eq!(audit["source"],"dashboard");
    assert_eq!(audit["transport"],"dashboard");
    assert_eq!(audit["requestedBy"],"dashboard-user");
    c.request("swarm.resume",json!({"swarmId":swarm_id})).unwrap();

    // HQ uses only the authenticated proxy, including the read-only preview.
    let rpc = |method, params| {
        let res = post_rpc(port, &cookie, None, true, method, params);
        let value: Value = serde_json::from_str(&res.body).unwrap();
        assert_eq!(value["ok"], true, "{method}: {value}");
        value["result"].clone()
    };
    let mut definition = rpc("swarm.define", json!({"goal":"HQ test", "acceptance":[{"text":"proof"}]}))["definition"].clone();
    assert_eq!(rpc("swarm.list", json!({}))["swarms"].as_array().unwrap().len(), 1);
    definition["autonomy"] = json!("supervised");
    definition["budgetCny"] = json!(10);
    let id = rpc("swarm.create", definition)["swarmId"].clone();
    let scope = json!({"swarmId":id});
    assert_eq!(rpc("coordinator.status", scope.clone())["state"], "running");
    rpc("swarm.setBudget", json!({"swarmId":id,"budgetCny":15,"reason":"test","changedBy":"dashboard-user"}));
    assert_eq!(rpc("budget.status", scope.clone())["budgetCny"], 15.0);
    rpc("swarm.pause", json!({"swarmId":id,"reason":"维护"}));
    assert_eq!(rpc("swarm.get", scope.clone())["swarm"]["pauseReason"], "维护");
    assert_eq!(rpc("swarm.resume", scope.clone())["state"], "running");
    assert_eq!(rpc("swarm.cancel", scope)["state"], "cancelled");
    assert_eq!(post_rpc(port, &cookie, None, true, "worker.spawn", json!({})).status, 403);

    // Dangerous runtime methods are not reachable from the dashboard allowlist.
    let res = post_rpc(port, &cookie, None, true, "runtime.shutdown", json!({}));
    assert_eq!(res.status, 403);
    // New observability surfaces are allowed through the read-only proxy allowlist.
    for method in [
        "resource.status",
        "proposal.list",
        "dispute.list",
        "template.list",
        "message.list",
        "handoff.list",
    ] {
        let params = if method.ends_with(".list") && method != "template.list" {
            json!({ "swarmId": swarm_id })
        } else {
            json!({})
        };
        let res = post_rpc(port, &cookie, None, true, method, params);
        assert_eq!(res.status, 200, "{method}: {}", res.body);
        let payload: Value = serde_json::from_str(&res.body).unwrap();
        assert_eq!(payload["ok"], true, "{method}: {payload}");
    }

    // Bearer auth also works for scripts.
    let res = http(
        port,
        &format!(
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert_eq!(res.status, 200);
    let status: Value = serde_json::from_str(&res.body).unwrap();
    assert_eq!(status["ok"], true);
    assert_eq!(status["result"]["state"], "running");

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
