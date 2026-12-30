//! Local Swarm command-center web dashboard.
//!
//! Binds only `127.0.0.1:<dashboardPort>` when configured, requires the
//! Runtime's `auth.token` (query token → HttpOnly SameSite=Strict cookie, or
//! Bearer), rejects cross-origin requests, and proxies a strict allowlist of
//! protocol methods through the Engine thread (never a second state authority).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::engine::EngineHandle;
use crate::lifecycle::{RuntimeLog, ShutdownSignal};
use crate::paths::SwarmRoot;
use crate::protocol::constant_time_eq;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const COOKIE_NAME: &str = "tango_swarm_token";

pub fn start(
    root: &SwarmRoot,
    token: &str,
    port: u16,
    engine: EngineHandle,
    signal: Arc<ShutdownSignal>,
    log: RuntimeLog,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    listener.set_nonblocking(true)?;
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    let token = token.to_string();
    let _root_path = root.path().to_path_buf();
    log.info(
        "runtime.dashboard_listening",
        json!({ "host": "127.0.0.1", "port": actual_port }),
    );
    std::thread::Builder::new()
        .name("swarm-dashboard".into())
        .spawn(move || {
            loop {
                if signal.is_requested() {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let engine = engine.clone();
                        let token = token.clone();
                        let log = log.clone();
                        let _ = std::thread::Builder::new()
                            .name("swarm-dashboard-conn".into())
                            .spawn(move || {
                                if let Err(error) =
                                    handle_connection(stream, &engine, &token, actual_port)
                                {
                                    log.debug(
                                        "dashboard.connection_error",
                                        json!({ "error": error }),
                                    );
                                }
                            });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(error) => {
                        log.warn(
                            "dashboard.accept_error",
                            json!({ "error": error.to_string() }),
                        );
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn query_param(&self, name: &str) -> Option<String> {
        for pair in self.query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key == name {
                return Some(percent_decode(value));
            }
        }
        None
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(((hi << 4) | lo) as u8);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, String> {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buffer, b"\r\n\r\n") {
            break pos;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err("headers too large".into());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let head_text = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head_text.lines();
    let request_line = lines.next().ok_or("missing request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?.to_uppercase();
    let target = parts.next().ok_or("missing target")?;
    let (path, query) = target
        .split_once('?')
        .map(|(p, q)| (p.to_string(), q.to_string()))
        .unwrap_or_else(|| (target.to_string(), String::new()));
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Err("body too large".into());
    }
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    body.truncate(content_length);
    Ok(Some(Request {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[String],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: frame-ancestors 'self' tauri: http://tauri.localhost https://tauri.localhost\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n",
        body.len()
    );
    for header in extra_headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn respond_json(stream: &mut TcpStream, status: u16, reason: &str, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    respond(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &[],
        &body,
    );
}

fn cookie_token(request: &Request) -> Option<String> {
    let header = request.header("cookie")?;
    for part in header.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix(&format!("{COOKIE_NAME}=")) {
            return Some(value.to_string());
        }
    }
    None
}

fn bearer_token(request: &Request) -> Option<String> {
    let header = request.header("authorization")?;
    let value = header.strip_prefix("Bearer ").or_else(|| header.strip_prefix("bearer "))?;
    Some(value.trim().to_string())
}

fn authorized(request: &Request, expected: &str) -> bool {
    // Localhost cookies span ports. An embedded view may have a valid bearer
    // for this Runtime and a stale cookie from another local dashboard.
    [cookie_token(request), bearer_token(request), request.query_param("token")]
        .into_iter()
        .flatten()
        .any(|value| constant_time_eq(expected.as_bytes(), value.as_bytes()))
}

fn origin_allowed(request: &Request, port: u16) -> bool {
    let Some(origin) = request.header("origin") else {
        return true;
    };
    let trimmed = origin.trim_end_matches('/');
    trimmed == format!("http://127.0.0.1:{port}")
        || trimmed == format!("http://localhost:{port}")
}

fn method_allowed(method: &str) -> bool {
    if method == "runtime.status" {
        return true;
    }
    let allowed_prefix = [
        "swarm.",
        "member.",
        "task.",
        "lease.",
        "deliverable.",
        "acceptance.",
        "message.",
        "action.",
        "approval.",
        "cost.",
        "budget.",
        "audit.",
        "handoff.",
        "worktree.",
        "integration.",
        "coordinator.",
        "proposal.",
        "dispute.",
        "template.",
        "archive.",
        "team.",
        "resource.",
        "member.grants",
    ];
    allowed_prefix.iter().any(|prefix| method.starts_with(prefix))
}

fn handle_connection(
    mut stream: TcpStream,
    engine: &EngineHandle,
    expected_token: &str,
    port: u16,
) -> Result<(), String> {
    // BSD accepted sockets can inherit O_NONBLOCK. Large bundles exceed the
    // send buffer, so use the bounded I/O timeouts set in read_request.
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    let Some(request) = read_request(&mut stream).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    if request.method == "OPTIONS" {
        respond(
            &mut stream,
            405,
            "Method Not Allowed",
            "application/json",
            &[],
            b"{\"error\":\"method not allowed\"}",
        );
        return Ok(());
    }
    if !origin_allowed(&request, port) {
        respond_json(
            &mut stream,
            403,
            "Forbidden",
            &json!({ "error": "cross-origin request rejected" }),
        );
        return Ok(());
    }
    if request.path == "/favicon.ico" {
        respond(&mut stream, 204, "No Content", "text/plain", &[], b"");
        return Ok(());
    }

    // Static shell for embedding (Tauri desktop iframe): contains no data; the page reads its
    // token from the URL fragment and sends it as Bearer on every API call.
    if request.method == "GET" && request.path == "/embed" {
        respond(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            &[],
            DASHBOARD_HTML.as_bytes(),
        );
        return Ok(());
    }

    // Like /embed, HQ serves only fixed, data-free assets. All state still goes
    // through the authenticated, same-origin RPC endpoint below.
    if request.method == "GET" {
        let asset: Option<(&str, &[u8])> = match request.path.as_str() {
            "/owner.js" => Some(("text/javascript", include_bytes!("owner.js"))),
            "/owner.css" => Some(("text/css", include_bytes!("owner.css"))),
            "/hq.js" => Some(("text/javascript", include_bytes!("hq.js"))),
            "/hq-console.js" => Some(("text/javascript", include_bytes!("hq-console.js"))),
            "/hq-data.js" => Some(("text/javascript", include_bytes!("hq-data.js"))),
            "/hq-scene.js" => Some(("text/javascript", include_bytes!("hq-scene.js"))),
            "/hq-engine.js" => Some(("text/javascript", include_bytes!("../vendor/hq-engine.js.gz"))),
            "/hq-license.txt" => Some(("text/plain", include_bytes!("../vendor/babylon-license.txt"))),
            path if path == "/hq" || path.starts_with("/hq/") => {
                Some(("text/html", include_bytes!("hq.html")))
            }
            _ => None,
        };
        if let Some((mime, bytes)) = asset {
            let mut headers = vec!["Cross-Origin-Resource-Policy: same-origin".to_string()];
            if request.path == "/hq-engine.js" {
                headers.push("Content-Encoding: gzip".to_string());
            }
            respond(&mut stream, 200, "OK", &format!("{mime}; charset=utf-8"), &headers, bytes);
            return Ok(());
        }
    }

    // Query-token bootstrap: validate token, set HttpOnly cookie, strip token from URL.
    if request.method == "GET" && request.path == "/" {
        if let Some(candidate) = request.query_param("token") {
            if constant_time_eq(expected_token.as_bytes(), candidate.as_bytes()) {
                let cookie = format!(
                    "Set-Cookie: {COOKIE_NAME}={expected_token}; HttpOnly; SameSite=Strict; Path=/"
                );
                respond(
                    &mut stream,
                    302,
                    "Found",
                    "text/plain",
                    &[cookie, "Location: /".to_string()],
                    b"",
                );
                return Ok(());
            }
        }
    }
    if !authorized(&request, expected_token) {
        respond_json(
            &mut stream,
            401,
            "Unauthorized",
            &json!({ "error": "valid runtime token required" }),
        );
        return Ok(());
    }

    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => {
            respond(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                &[],
                DASHBOARD_HTML.as_bytes(),
            );
        }
        ("GET", "/api/status") => match engine.dashboard_call("runtime.status", json!({})) {
            Ok(value) => respond_json(&mut stream, 200, "OK", &json!({ "ok": true, "result": value })),
            Err(error) => respond_json(
                &mut stream,
                200,
                "OK",
                &json!({ "ok": false, "error": { "code": error.code.as_str(), "message": error.message } }),
            ),
        },
        ("POST", "/api/rpc") => {
            if request.header("x-tango-dashboard") != Some("1") {
                respond_json(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({ "error": "missing dashboard CSRF header" }),
                );
                return Ok(());
            }
            let body: Value = match serde_json::from_slice(&request.body) {
                Ok(value) => value,
                Err(_) => {
                    respond_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "error": "invalid JSON body" }),
                    );
                    return Ok(());
                }
            };
            let Some(method) = body.get("method").and_then(Value::as_str) else {
                respond_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "method required" }),
                );
                return Ok(());
            };
            if !method_allowed(method) {
                respond_json(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({ "error": format!("method {method} not allowed from dashboard") }),
                );
                return Ok(());
            }
            let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
            match engine.dashboard_call(method, params) {
                Ok(result) => respond_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({ "ok": true, "result": result }),
                ),
                Err(error) => respond_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({
                        "ok": false,
                        "error": {
                            "code": error.code.as_str(),
                            "message": error.message,
                            "details": error.details,
                        }
                    }),
                ),
            }
        }
        _ => respond_json(
            &mut stream,
            404,
            "Not Found",
            &json!({ "error": "not found" }),
        ),
    }
    let _ = Ordering::SeqCst;
    Ok(())
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const DASHBOARD_HTML: &str = include_str!("dashboard.html");

// Keep unused helper referenced when embedded HTML is tested.
#[allow(dead_code)]
fn _escape(value: &str) -> String {
    html_escape(value)
}
