//! Phase 3 remote-node transport adapter.
//!
//! This module is intentionally narrow. It moves only the six authenticated
//! Swarm remote methods over OpenSSH JSONL; it does not talk to SQLite, does
//! not listen on a TCP port, and does not expose a shell.
//!
//! Two roles live here:
//!
//! - Runtime role: [`gateway`] runs as the dedicated forced command configured
//!   for one remote node's SSH key. The trusted node id comes from the forced
//!   command argv, is injected into every forwarded request, and client-supplied
//!   identity/session fields are overwritten or rejected.
//! - Worker role: [`Channel`] opens a pre-provisioned OpenSSH host alias with a
//!   fixed, non-shell command line and sends JSONL requests to that gateway.

#![allow(dead_code)]

use std::io::{self, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use tango_swarm::client::Client;
use tango_swarm::paths::SwarmRoot;

/// Maximum bytes for one JSONL line, excluding the newline.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = MAX_LINE_BYTES;
const MAX_PARAMS_BYTES: usize = 900 * 1024;
const MAX_METHOD_BYTES: usize = 64;
const MAX_NODE_BYTES: usize = 256;
const MAX_SESSION_BYTES: usize = 256;
const MAX_HOST_BYTES: usize = 253;
const MAX_KEY_BYTES: usize = 64;
const MAX_OBJECT_KEYS: usize = 128;
const MAX_ARRAY_ITEMS: usize = 256;
const MAX_DEPTH: usize = 8;

const ALLOWED_METHODS: &[&str] = &[
    "remote.connect",
    "remote.claim",
    "remote.heartbeat",
    "remote.finish",
    "remote.fail",
    "remote.disconnect",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GatewayError {
    code: &'static str,
    message: &'static str,
}

impl GatewayError {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

fn invalid_request() -> GatewayError {
    GatewayError::new("INVALID_REQUEST", "transport: invalid request")
}

fn invalid_params() -> GatewayError {
    GatewayError::new("INVALID_PARAMS", "transport: invalid params")
}

fn reserved_key() -> GatewayError {
    GatewayError::new("RESERVED_KEY", "transport: reserved param key")
}

fn method_not_allowed() -> GatewayError {
    GatewayError::new("METHOD_NOT_ALLOWED", "transport: method not allowed")
}

fn payload_too_large() -> GatewayError {
    GatewayError::new("PAYLOAD_TOO_LARGE", "transport: payload too large")
}

fn session_required() -> GatewayError {
    GatewayError::new("SESSION_REQUIRED", "transport: session required")
}

fn session_invalid() -> GatewayError {
    GatewayError::new("SESSION_INVALID", "transport: session invalid")
}

fn session_mismatch() -> GatewayError {
    GatewayError::new("SESSION_MISMATCH", "transport: session mismatch")
}

fn session_forbidden() -> GatewayError {
    GatewayError::new("SESSION_FORBIDDEN", "transport: session forbidden")
}

fn already_connected() -> GatewayError {
    GatewayError::new("ALREADY_CONNECTED", "transport: already connected")
}

fn session_ended() -> GatewayError {
    GatewayError::new("SESSION_ENDED", "transport: session ended")
}

fn malformed_runtime_result() -> GatewayError {
    GatewayError::new(
        "MALFORMED_RUNTIME_RESULT",
        "transport: runtime result invalid",
    )
}

fn io_error() -> GatewayError {
    GatewayError::new("IO_ERROR", "transport: io error")
}

fn method_allowed(method: &str) -> bool {
    ALLOWED_METHODS.contains(&method)
}

fn terminal_method(method: &str) -> bool {
    method == "remote.finish" || method == "remote.fail" || method == "remote.disconnect"
}

fn valid_identifier(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':'))
}

fn valid_node_id(node: &str) -> bool {
    valid_identifier(node, MAX_NODE_BYTES)
}

fn is_simple_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_METHOD_BYTES
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn is_param_key(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return false;
    }
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_reserved_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "nodeid"
            | "sessionid"
            | "token"
            | "auth"
            | "authtoken"
            | "secret"
            | "password"
            | "key"
            | "apikey"
            | "privatekey"
            | "publickey"
            | "authorizedkeys"
            | "authorized_keys"
            | "knownhosts"
            | "known_hosts"
            | "knownhostsfile"
            | "identityfile"
            | "identity_file"
            | "gatewayevidence"
            | "gateway_evidence"
            | "hostkeyfingerprint"
            | "host_key_fingerprint"
            | "gatewaygeneration"
            | "generation"
            | "identity"
            | "ssh"
            | "sshcommand"
            | "command"
            | "args"
            | "shell"
            | "pty"
            | "stdin"
            | "stdout"
            | "stderr"
            | "db"
            | "database"
            | "sqlite"
            | "path"
            | "filepath"
            | "root"
            | "swarmroot"
            | "home"
            | "homepath"
    )
}

fn validate_key(key: &str) -> Result<(), GatewayError> {
    if !is_param_key(key) {
        return Err(invalid_params());
    }
    if is_reserved_key(key) {
        return Err(reserved_key());
    }
    Ok(())
}

fn validate_string(value: &str) -> Result<(), GatewayError> {
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(invalid_params());
    }
    Ok(())
}

fn validate_value(value: &Value, depth: usize) -> Result<(), GatewayError> {
    if depth > MAX_DEPTH {
        return Err(invalid_params());
    }
    match value {
        Value::Object(map) => {
            if map.len() > MAX_OBJECT_KEYS {
                return Err(invalid_params());
            }
            for (key, nested) in map {
                validate_key(key)?;
                validate_value(nested, depth + 1)?;
            }
        }
        Value::Array(items) => {
            if items.len() > MAX_ARRAY_ITEMS {
                return Err(invalid_params());
            }
            for item in items {
                validate_value(item, depth + 1)?;
            }
        }
        Value::String(text) => validate_string(text)?,
        _ => {}
    }
    Ok(())
}

fn contains_ci(map: &Map<String, Value>, key: &str) -> bool {
    map.keys().any(|k| k.eq_ignore_ascii_case(key))
}

fn remove_ci_all(map: &mut Map<String, Value>, key: &str) -> Option<Value> {
    let matching: Vec<String> = map
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(key))
        .cloned()
        .collect();
    if matching.is_empty() {
        return None;
    }
    let mut first = None;
    for k in matching {
        if let Some(v) = map.remove(&k) {
            if first.is_none() {
                first = Some(v);
            }
        }
    }
    first
}

fn ensure_size(value: &Value, limit: usize) -> Result<(), GatewayError> {
    let bytes = serde_json::to_vec(value).map_err(|_| payload_too_large())?;
    if bytes.len() > limit {
        return Err(payload_too_large());
    }
    Ok(())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.bytes().zip(b.bytes()) {
        diff |= left ^ right;
    }
    diff == 0
}

fn sanitize_params(
    method: &str,
    params: Value,
    node_id: &str,
    pinned_session: Option<&str>,
) -> Result<Value, GatewayError> {
    let mut map = match params {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        _ => return Err(invalid_params()),
    };

    let session_id = if method == "remote.connect" {
        if contains_ci(&map, "sessionId") {
            return Err(session_forbidden());
        }
        None
    } else {
        let raw = remove_ci_all(&mut map, "sessionId").ok_or_else(session_required)?;
        let sid = raw
            .as_str()
            .filter(|s| valid_identifier(s, MAX_SESSION_BYTES))
            .ok_or_else(session_invalid)?;
        match pinned_session {
            Some(expected) if constant_time_eq(expected, sid) => {}
            _ => return Err(session_mismatch()),
        }
        Some(sid.to_string())
    };

    remove_ci_all(&mut map, "nodeId");
    let mut cleaned = Value::Object(map);
    validate_value(&cleaned, 0)?;
    ensure_size(&cleaned, MAX_PARAMS_BYTES)?;

    let obj = cleaned.as_object_mut().ok_or_else(invalid_params)?;
    obj.insert("nodeId".to_string(), Value::String(node_id.to_string()));
    if let Some(sid) = session_id {
        obj.insert("sessionId".to_string(), Value::String(sid));
    }
    ensure_size(&cleaned, MAX_PARAMS_BYTES)?;
    Ok(cleaned)
}

fn parse_request(value: Value) -> Result<(Value, String, Value), GatewayError> {
    let mut obj = match value {
        Value::Object(obj) => obj,
        _ => return Err(invalid_request()),
    };
    let id = obj
        .remove("id")
        .filter(|v| v.as_u64().is_some() || v.is_string())
        .unwrap_or(Value::Null);
    let method = match obj.remove("method") {
        Some(Value::String(method)) if !method.is_empty() && method.len() <= MAX_METHOD_BYTES => {
            method
        }
        _ => return Err(invalid_request()),
    };
    let params = obj.remove("params").unwrap_or_else(|| json!({}));
    let params = if params.is_null() { json!({}) } else { params };
    if !matches!(params, Value::Object(_) | Value::Null) {
        return Err(invalid_params());
    }
    Ok((id, method, params))
}

fn session_id_from_result(result: &Value) -> Option<String> {
    let session_id = result.get("sessionId").and_then(Value::as_str)?;
    if valid_identifier(session_id, MAX_SESSION_BYTES) {
        Some(session_id.to_string())
    } else {
        None
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({ "id": id, "ok": true, "result": result })
}

fn error_response(id: Value, error: GatewayError) -> Value {
    json!({ "id": id, "ok": false, "error": error.message, "code": error.code })
}

fn write_response_line<W: Write>(writer: &mut W, response: &Value) -> Result<(), GatewayError> {
    let mut bytes = serde_json::to_vec(response).map_err(|_| io_error())?;
    if bytes.len() < MAX_RESPONSE_BYTES {
        bytes.push(b'\n');
        writer.write_all(&bytes).map_err(|_| io_error())?;
        writer.flush().map_err(|_| io_error())?;
        return Ok(());
    }

    let id = response.get("id").cloned().unwrap_or(Value::Null);
    let fallback = error_response(id, payload_too_large());
    let mut fallback_bytes = serde_json::to_vec(&fallback).map_err(|_| io_error())?;
    fallback_bytes.push(b'\n');
    writer.write_all(&fallback_bytes).map_err(|_| io_error())?;
    writer.flush().map_err(|_| io_error())?;
    Err(payload_too_large())
}

fn fail_request<W: Write>(writer: &mut W, id: Value, error: GatewayError) -> GatewayError {
    let _ = write_response_line(writer, &error_response(id, error));
    error
}

fn normalize_service_error(error: GatewayError) -> GatewayError {
    GatewayError::new(error.code, "transport: runtime_error")
}

trait LocalRpc {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, GatewayError>;
}

impl<S: LocalRpc + ?Sized> LocalRpc for &mut S {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, GatewayError> {
        (*self).request(method, params)
    }
}

impl LocalRpc for Client {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, GatewayError> {
        Client::request(self, method, params)
            .map_err(|error| GatewayError::new(error.code.as_str(), "transport: runtime_error"))
    }
}

#[derive(Default)]
struct SessionState {
    session_id: Option<String>,
    terminal: bool,
}

/// Processes a JSONL remote transport stream for one forced-command SSH session.
fn process_gateway<R: Read, W: Write, S: LocalRpc + ?Sized>(
    reader: R,
    writer: &mut W,
    node_id: &str,
    service: &mut S,
) -> Result<(), GatewayError> {
    if !valid_node_id(node_id) {
        return Err(invalid_request());
    }

    let mut buffered = BufReader::new(reader);
    let mut state = SessionState::default();

    loop {
        let line = match read_capped_line(&mut buffered) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => return Err(fail_request(writer, Value::Null, error)),
        };
        if line.trim().is_empty() {
            continue;
        }

        let parsed = match serde_json::from_str::<Value>(&line) {
            Ok(value) => value,
            Err(_) => return Err(fail_request(writer, Value::Null, invalid_request())),
        };
        let (id, method, params) = match parse_request(parsed) {
            Ok(request) => request,
            Err(error) => return Err(fail_request(writer, Value::Null, error)),
        };

        if !method_allowed(&method) {
            return Err(fail_request(writer, id, method_not_allowed()));
        }
        if state.terminal {
            return Err(fail_request(writer, id, session_ended()));
        }
        if method == "remote.connect" {
            if state.session_id.is_some() {
                return Err(fail_request(writer, id, already_connected()));
            }
        } else if state.session_id.is_none() {
            return Err(fail_request(writer, id, session_required()));
        }

        let forwarded_params =
            match sanitize_params(&method, params, node_id, state.session_id.as_deref()) {
                Ok(cleaned) => cleaned,
                Err(error) => return Err(fail_request(writer, id, error)),
            };

        match service.request(&method, forwarded_params) {
            Ok(result) => {
                let response = if method == "remote.connect" {
                    match session_id_from_result(&result) {
                        Some(session_id) => {
                            state.session_id = Some(session_id);
                            ok_response(id, result)
                        }
                        None => return Err(fail_request(writer, id, malformed_runtime_result())),
                    }
                } else {
                    if terminal_method(&method) {
                        state.session_id = None;
                        state.terminal = true;
                    }
                    ok_response(id, result)
                };
                write_response_line(writer, &response)?;
            }
            Err(error) => {
                let public = normalize_service_error(error);
                write_response_line(writer, &error_response(id, public))?;
            }
        }
    }

    Ok(())
}

/// Runtime-side forced-command gateway.
///
/// The caller (CLI wiring) invokes this from the process started by OpenSSH with
/// a trusted `--node <id>` value from the forced command. It never runs SQL;
/// all work goes through an authenticated local `Client`.
pub fn gateway(root: &SwarmRoot, node: &str) -> Result<(), String> {
    if !valid_node_id(node) {
        return Err("transport: invalid node id".to_string());
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    let client =
        Client::connect_local(root).map_err(|_| "transport: runtime unavailable".to_string())?;
    let mut client = client;
    process_gateway(stdin.lock(), &mut writer, node, &mut client)
        .map_err(|error| error.message.to_string())
}

fn read_capped_line<R: Read>(reader: &mut BufReader<R>) -> Result<Option<String>, GatewayError> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 1];
    let mut saw_newline = false;

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let byte = buf[0];
                if byte == b'\n' {
                    saw_newline = true;
                    break;
                }
                if bytes.len() >= MAX_LINE_BYTES {
                    return Err(payload_too_large());
                }
                bytes.push(byte);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(io_error()),
        }
    }

    if !saw_newline && bytes.is_empty() {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Ok(Some(String::new()));
    }
    String::from_utf8(bytes)
        .map_err(|_| invalid_request())
        .map(Some)
}

fn is_valid_ssh_host(host: &str) -> bool {
    valid_identifier(host, MAX_HOST_BYTES) && !host.starts_with('-')
}

fn ssh_argv(host: &str) -> Result<Vec<String>, String> {
    if !is_valid_ssh_host(host) {
        return Err("transport: invalid host alias".to_string());
    }
    Ok(vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        "ForwardAgent=no".to_string(),
        "-o".to_string(),
        "ForwardX11=no".to_string(),
        "-o".to_string(),
        "ClearAllForwardings=yes".to_string(),
        "-T".to_string(),
        host.to_string(),
    ])
}

fn parse_response(line: &str, expected_id: u64) -> Result<Value, String> {
    let value: Value =
        serde_json::from_str(line).map_err(|_| "transport: malformed response".to_string())?;
    let obj = value
        .as_object()
        .ok_or_else(|| "transport: malformed response".to_string())?;
    let id = obj
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| "transport: missing response id".to_string())?;
    if id != expected_id {
        return Err("transport: response id mismatch".to_string());
    }
    if obj.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(obj.get("result").cloned().unwrap_or(Value::Null));
    }

    let error = obj
        .get("error")
        .and_then(Value::as_str)
        .filter(|message| is_simple_identifier(message))
        .unwrap_or("remote_error");
    Err(format!("transport: {error}"))
}

/// Worker-side persistent SSH channel to one remote gateway.
pub struct Channel {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    closed: bool,
}

impl Channel {
    /// Opens `ssh <host>` using the fixed strict option set. The host must be a
    /// pre-provisioned alias whose server key is already pinned.
    pub fn open(host: &str) -> Result<Self, String> {
        let argv = ssh_argv(host)?;
        let mut child = Command::new("ssh")
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "transport: ssh unavailable".to_string())?;
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("transport: ssh stdin unavailable".to_string());
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("transport: ssh stdout unavailable".to_string());
            }
        };
        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: 1,
            closed: false,
        })
    }

    /// Sends one allowed JSONL method and waits for the matching response.
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if self.closed {
            return Err("transport: channel closed".to_string());
        }
        if !method_allowed(method) {
            return Err("transport: method not allowed".to_string());
        }
        let params = match params {
            Value::Object(map) => Value::Object(map),
            Value::Null => json!({}),
            _ => return Err("transport: params must be an object".to_string()),
        };
        if self.next_id == u64::MAX {
            return Err("transport: too many requests".to_string());
        }
        let id = self.next_id;
        self.next_id = id + 1;

        let request = json!({ "id": id, "method": method, "params": params });
        let mut payload = serde_json::to_vec(&request)
            .map_err(|_| "transport: request encoding failed".to_string())?;
        if payload.len() + 1 > MAX_LINE_BYTES {
            return Err("transport: payload too large".to_string());
        }
        payload.push(b'\n');
        self.write_all(&payload)?;

        loop {
            let line = match read_capped_line(&mut self.stdout) {
                Ok(Some(line)) => line,
                Ok(None) => {
                    self.mark_closed();
                    return Err("transport: remote closed".to_string());
                }
                Err(error) => {
                    self.mark_closed();
                    return Err(error.message.to_string());
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            return match parse_response(&line, id) {
                Ok(result) => Ok(result),
                Err(error) => {
                    self.mark_closed();
                    Err(error)
                }
            };
        }
    }

    /// Closes the request stream and waits briefly for the remote forced command
    /// to exit; if it does not exit, kills it before returning.
    pub fn cleanup(&mut self) -> Result<(), String> {
        self.mark_closed();
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err("transport: remote gateway exited with error".to_string())
                    }
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("transport: remote gateway cleanup timeout".to_string());
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("transport: cleanup failed".to_string());
                }
            }
        }
    }

    fn write_all(&mut self, payload: &[u8]) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "transport: channel closed".to_string())?;
        stdin
            .write_all(payload)
            .and_then(|_| stdin.flush())
            .map_err(|_| {
                self.mark_closed();
                "transport: write failed".to_string()
            })
    }

    fn mark_closed(&mut self) {
        self.closed = true;
        self.stdin = None;
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::Cursor;

    #[derive(Default)]
    struct MockRuntime {
        responses: VecDeque<Result<Value, GatewayError>>,
        calls: Vec<(String, Value)>,
    }

    impl MockRuntime {
        fn new(responses: Vec<Result<Value, GatewayError>>) -> Self {
            Self {
                responses: responses.into(),
                calls: Vec::new(),
            }
        }
    }

    impl LocalRpc for MockRuntime {
        fn request(&mut self, method: &str, params: Value) -> Result<Value, GatewayError> {
            self.calls.push((method.to_string(), params));
            self.responses
                .pop_front()
                .unwrap_or_else(|| Ok(json!({ "ok": true })))
        }
    }

    fn request_line(id: u64, method: &str, params: Value) -> String {
        format!(
            "{}\n",
            serde_json::to_string(&json!({ "id": id, "method": method, "params": params }))
                .unwrap()
        )
    }

    fn response_lines(output: &[u8]) -> Vec<Value> {
        output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    #[test]
    fn rejects_unknown_method_before_runtime() {
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![]);
        let error = process_gateway(
            Cursor::new(request_line(1, "remote.exec", json!({}))),
            &mut output,
            "node-a",
            &mut runtime,
        )
        .unwrap_err();

        assert_eq!(error.code, "METHOD_NOT_ALLOWED");
        assert!(runtime.calls.is_empty());
        let responses = response_lines(&output);
        assert_eq!(responses[0]["ok"], json!(false));
        assert_eq!(responses[0]["code"], json!("METHOD_NOT_ALLOWED"));
    }

    #[test]
    fn gateway_rejects_peer_supplied_authority() {
        for key in [
            "gatewayEvidence",
            "GatewayEvidence",
            "hostKeyFingerprint",
            "generation",
        ] {
            assert!(
                sanitize_params("remote.connect", json!({(key): "fake"}), "alpha", None).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn overwrites_node_id_and_pins_runtime_session() {
        let input = format!(
            "{}{}{}",
            request_line(1, "remote.connect", json!({ "nodeId": "evil" })),
            request_line(2, "remote.claim", json!({ "sessionId": "session-1" })),
            request_line(3, "remote.heartbeat", json!({ "sessionId": "other" }))
        );
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![
            Ok(json!({ "sessionId": "session-1" })),
            Ok(json!({ "claim": "task-1" })),
        ]);

        let error = process_gateway(
            Cursor::new(input),
            &mut output,
            "trusted-node",
            &mut runtime,
        )
        .unwrap_err();

        assert_eq!(error.code, "SESSION_MISMATCH");
        assert_eq!(runtime.calls.len(), 2);
        assert_eq!(runtime.calls[0].1["nodeId"], json!("trusted-node"));
        assert_eq!(runtime.calls[1].1["nodeId"], json!("trusted-node"));
        assert_eq!(runtime.calls[1].1["sessionId"], json!("session-1"));
    }

    #[test]
    fn requires_session_after_connect() {
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![]);
        let error = process_gateway(
            Cursor::new(request_line(1, "remote.claim", json!({}))),
            &mut output,
            "node-a",
            &mut runtime,
        )
        .unwrap_err();

        assert_eq!(error.code, "SESSION_REQUIRED");
        assert!(runtime.calls.is_empty());
    }

    #[test]
    fn connect_must_return_session_id() {
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![Ok(json!({ "status": "missing-session" }))]);
        let error = process_gateway(
            Cursor::new(request_line(1, "remote.connect", json!({}))),
            &mut output,
            "node-a",
            &mut runtime,
        )
        .unwrap_err();

        assert_eq!(error.code, "MALFORMED_RUNTIME_RESULT");
        assert_eq!(runtime.calls.len(), 1);
    }

    #[test]
    fn sanitizes_runtime_errors() {
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![Err(GatewayError::new(
            "INTERNAL",
            "secret token /home/private",
        ))]);
        process_gateway(
            Cursor::new(request_line(1, "remote.connect", json!({}))),
            &mut output,
            "node-a",
            &mut runtime,
        )
        .unwrap();

        let responses = response_lines(&output);
        assert_eq!(responses[0]["ok"], json!(false));
        assert_eq!(responses[0]["code"], json!("INTERNAL"));
        assert_eq!(responses[0]["error"], json!("transport: runtime_error"));
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains("secret"));
        assert!(!text.contains("/home"));
    }

    #[test]
    fn terminal_method_pins_connection_closed_after_finish() {
        let input = format!(
            "{}{}{}",
            request_line(1, "remote.connect", json!({})),
            request_line(2, "remote.finish", json!({ "sessionId": "session-1" })),
            request_line(3, "remote.heartbeat", json!({ "sessionId": "session-1" }))
        );
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![
            Ok(json!({ "sessionId": "session-1" })),
            Ok(json!({ "accepted": true })),
        ]);

        let error =
            process_gateway(Cursor::new(input), &mut output, "node-a", &mut runtime).unwrap_err();

        assert_eq!(error.code, "SESSION_ENDED");
        assert_eq!(runtime.calls.len(), 2);
    }

    #[test]
    fn rejects_reserved_params() {
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![]);
        let error = process_gateway(
            Cursor::new(request_line(
                1,
                "remote.connect",
                json!({ "nested": { "identity_file": "/home/x/key" } }),
            )),
            &mut output,
            "node-a",
            &mut runtime,
        )
        .unwrap_err();

        assert_eq!(error.code, "RESERVED_KEY");
        assert!(runtime.calls.is_empty());
    }

    #[test]
    fn enforces_line_size_limit() {
        let mut line = request_line(1, "remote.connect", json!({ "x": 0 }));
        line.pop();
        while line.len() <= MAX_LINE_BYTES {
            line.push('x');
        }
        line.push('\n');

        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![]);
        let error =
            process_gateway(Cursor::new(line), &mut output, "node-a", &mut runtime).unwrap_err();

        assert_eq!(error.code, "PAYLOAD_TOO_LARGE");
        assert!(runtime.calls.is_empty());
    }

    #[test]
    fn skips_blank_lines() {
        let input = format!("\n   \n{}", request_line(1, "remote.unknown", json!({})));
        let mut output = Vec::new();
        let mut runtime = MockRuntime::new(vec![]);
        let error =
            process_gateway(Cursor::new(input), &mut output, "node-a", &mut runtime).unwrap_err();

        assert_eq!(error.code, "METHOD_NOT_ALLOWED");
        assert_eq!(response_lines(&output).len(), 1);
    }

    #[test]
    fn framing_helpers_parse_responses() {
        assert_eq!(
            parse_response(r#"{"id":7,"ok":true,"result":{"a":1}}"#, 7).unwrap()["a"],
            json!(1)
        );
        assert_eq!(
            parse_response(
                r#"{"id":7,"ok":false,"error":"runtime_error","code":"CONFLICT"}"#,
                7
            )
            .unwrap_err(),
            "transport: runtime_error"
        );
        assert!(parse_response(r#"{"id":8,"ok":true,"result":null}"#, 7).is_err());
    }

    #[test]
    fn ssh_argv_is_fixed_and_validates_host() {
        assert!(ssh_argv("-oProxyCommand=sh").is_err());
        assert!(ssh_argv("host;rm -rf").is_err());
        let argv = ssh_argv("swarm-node-1").unwrap();
        assert_eq!(argv.last().unwrap(), "swarm-node-1");
        assert!(argv.iter().any(|arg| arg == "-T"));
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "-o" && pair[1] == "StrictHostKeyChecking=yes"));
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "-o" && pair[1] == "ClearAllForwardings=yes"));
    }
}
