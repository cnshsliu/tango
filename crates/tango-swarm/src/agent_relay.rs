//! Native model relay between a supervised worker agent and the Swarm Runtime.
//!
//! In relay mode the worker agent runs the Tango headless binary with the synthetic
//! `swarm/runtime` model (`TANGO_SWARM_MODEL_STDIO=1`). The child never receives a member or
//! session token and has no network access: every model call emits one bounded
//! `TANGO_MODEL_V1 <json>` line on stdout, this wrapper forwards only the request body to the
//! Runtime's `model.request` RPC with its fenced assignment, and writes one response line back
//! to the child's stdin. Any error fails closed and is reported to the child with a generic
//! message; RPC error details are never forwarded. Task audit retains only a bounded safe reason
//! code from a fixed allowlist, never the raw RPC message.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::protocol::{ErrorCode, RpcError};

use crate::worker_guard::{LeaseGuard, ManagedChild};

/// Must match `tango_core::swarm_model_stdio::MODEL_ID`.
pub const MODEL_ID: &str = "swarm/runtime";
/// Must match `tango_core::swarm_model_stdio::PREFIX`.
pub const MODEL_PREFIX: &str = "TANGO_MODEL_V1 ";
/// Upper bound for one frame line read from the child's stdout (2 MiB).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
/// Upper bound for one response line written to the child's stdin. Matches the child's
/// `MAX_RESPONSE_BYTES` (2 MiB) so the child never rejects a relayed response for size.
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of model exchanges in one supervised invocation.
pub const MAX_FRAMES: usize = 512;
/// Maximum total frame bytes relayed in one supervised invocation (32 MiB).
pub const MAX_TOTAL_FRAME_BYTES: usize = 32 * 1024 * 1024;
/// Maximum non-frame stdout retained as evidence (the deliverable truncates further).
pub const MAX_EVIDENCE_BYTES: usize = 64 * 1024;
/// Maximum stderr retained; the stream is always drained to avoid blocking the child.
pub const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Per-exchange RPC timeout for `model.request`.
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(195);
/// Transparent recovery rounds after the Runtime's own bounded proxy retries.
/// The child keeps waiting for the same model call; no new turn or task
/// attempt starts, so a provider outage cannot spend task attempts.
const TRANSIENT_MODEL_RETRIES: u64 = 3;
/// How long a relay waits for an operator to approve a model request.
pub const APPROVAL_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
const APPROVAL_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Grace period for a child to observe a relay error line and exit before it is killed.
pub const RELAY_ERROR_GRACE: Duration = Duration::from_secs(5);
/// Generic error line sent to the child on any relay failure.
pub const GENERIC_ERROR: &str = "swarm model relay failed";
/// Environment variables passed through to a direct agent subprocess.
const ALLOWED_ENV: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SYSTEMROOT",
    "SystemDrive",
    "ComSpec",
    "COMSPEC",
    "WINDIR",
    "windir",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "TMPDIR",
    "TEMP",
    "TMP",
];

/// Resolves the requested agent model into `(effective model, relay mode)`.
///
/// An omitted model defaults to the native relay model. `swarm/runtime` selects relay mode;
/// every other explicit model keeps the legacy direct invocation.
pub fn resolve_model(model: Option<&str>) -> (String, bool) {
    match model {
        None => (MODEL_ID.to_string(), true),
        Some(m) if m == MODEL_ID => (m.to_string(), true),
        Some(m) => (m.to_string(), false),
    }
}

/// Replaces the direct agent subprocess environment with an allowlist.
///
/// `env_clear` drops the parent's secrets (including gateway keys, proxy credentials and any
/// ambient tokens). The OS sandbox may have configured `TEMP`/`TMP` on the command (Windows
/// AppContainer scratch); those explicit values are preserved. `HOME`, `USERPROFILE` and
/// `TANGO_HOME` all point at the private per-task home directory.
pub fn sanitize_agent_environment(command: &mut Command, home: &Path) {
    let sandbox_temp: Vec<(OsString, OsString)> = command
        .get_envs()
        .filter_map(|(key, value)| value.map(|value| (key.to_os_string(), value.to_os_string())))
        .filter(|(key, _)| matches!(key.to_str(), Some("TEMP") | Some("TMP")))
        .collect();
    command.env_clear();
    for key in ALLOWED_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in sandbox_temp {
        command.env(key, value);
    }
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TANGO_HOME", home);
}

/// Fenced assignment identity carried into every `model.request`.
pub struct RelayIds<'a> {
    pub swarm_id: &'a str,
    pub member_id: &'a str,
    pub task_id: &'a str,
    pub lease_id: &'a str,
    pub fencing_token: i64,
    pub session_token: &'a str,
}

/// Result of one relayed agent process.
pub struct RelayResult {
    /// Child stdout with `TANGO_MODEL_V1 ` frame lines removed and retained up to
    /// [`MAX_EVIDENCE_BYTES`].
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub success: bool,
    /// Generic relay failure description plus an optional safe reason code when any exchange
    /// failed or the protocol was violated. When set, the caller must fail the task even if the
    /// child exited 0. Raw RPC messages never appear here.
    pub relay_error: Option<String>,
}

fn pending_approval_id(error: &RpcError) -> Option<String> {
    if error.code != ErrorCode::Conflict {
        return None;
    }
    let details = &error.details;
    if details.get("state").and_then(Value::as_str) == Some("intended")
        && details.get("requiresApproval").and_then(Value::as_bool) == Some(true)
    {
        return details
            .get("approvalId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
    }
    None
}

fn wait_for_model_approval(
    client: &Client,
    swarm_id: &str,
    approval_id: &str,
    lost: &impl Fn() -> bool,
) -> bool {
    let deadline = Instant::now() + APPROVAL_WAIT_TIMEOUT;
    loop {
        if lost() {
            return false;
        }
        if let Ok(value) = client.request_with_timeout(
            "approval.list",
            json!({ "swarmId": swarm_id }),
            Duration::from_secs(10),
        ) {
            if let Some(approval) = value
                .get("approvals")
                .and_then(Value::as_array)
                .and_then(|items| items.iter().find(|item| item["approvalId"] == approval_id))
            {
                match approval.get("status").and_then(Value::as_str) {
                    Some("approved") => return true,
                    Some("denied") => return false,
                    _ => {}
                }
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(APPROVAL_POLL_INTERVAL);
    }
}

fn transient_model_status(status: i64) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn transient_backoff_ms(round: u64) -> u64 {
    match round {
        1 => 2_000,
        2 => 5_000,
        _ => 10_000,
    }
}

fn generic_error_line() -> String {
    format!("{}\n", json!({ "error": GENERIC_ERROR }))
}

/// Diagnostic retained on the operator/task-audit side. The child still receives only
/// `GENERIC_ERROR`; raw RPC messages can contain server internals or credential-shaped text.
fn relay_rpc_error(error: &RpcError) -> String {
    let reason = match error.message.as_str() {
        "model proxy is not configured" => "model_proxy_not_configured",
        "secret value is not available" | "model secret unavailable" => {
            "model_secret_unavailable"
        }
        "secret reference not found" => "model_secret_not_found",
        "invalid or revoked member session token for this member/swarm" => {
            "model_session_rejected"
        }
        "member session is expired or member stopped" => "model_session_expired",
        _ => "model_request_rejected",
    };
    format!("{GENERIC_ERROR} ({reason})")
}

fn write_response(stdin: &mut impl Write, line: &str) -> std::io::Result<()> {
    stdin.write_all(line.as_bytes())?;
    stdin.flush()
}

fn send_generic_error(stdin: &mut Option<std::process::ChildStdin>) {
    if let Some(writer) = stdin.as_mut() {
        let _ = write_response(writer, &generic_error_line());
    }
}

fn drain_bounded<R: Read>(mut reader: R, limit: usize) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < limit {
                    let take = (limit - kept.len()).min(n);
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Reads one newline-terminated line (or the final unterminated line at EOF), retaining at most
/// `max` bytes. The remainder of an oversized line is drained and reported via the overflow
/// flag so the caller can fail closed instead of buffering unbounded output.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut out = Vec::new();
    let mut overflow = false;
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break;
        }
        saw_any = true;
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len() + take <= max {
                out.extend_from_slice(&available[..take]);
            } else {
                let room = max.saturating_sub(out.len());
                out.extend_from_slice(&available[..room.min(take)]);
                overflow = true;
            }
            reader.consume(take);
            break;
        }
        let len = available.len();
        if out.len() + len <= max {
            out.extend_from_slice(available);
        } else {
            let room = max.saturating_sub(out.len());
            out.extend_from_slice(&available[..room]);
            overflow = true;
        }
        reader.consume(len);
    }
    Ok(Some((out, overflow)))
}

/// Runs relay mode over an already-spawned, process-group-isolated child.
///
/// When `guard` reports a lost lease or pause request, no further model request is issued,
/// relayed responses are not written back, and the child tree is terminated.
pub fn run_relay_child(
    child: &mut ManagedChild,
    client: &Client,
    ids: &RelayIds<'_>,
    guard: Option<&LeaseGuard>,
) -> std::io::Result<RelayResult> {
    let mut stdin = child.child_mut().stdin.take();
    let stdout = child.child_mut().stdout.take();
    let stderr = child.child_mut().stderr.take();
    let lost = || guard.is_some_and(|guard| guard.lost());

    // Drain stderr concurrently and bound what is retained so a chatty child cannot deadlock
    // on a full pipe buffer.
    let stderr_thread =
        stderr.map(|stream| std::thread::spawn(move || drain_bounded(stream, MAX_STDERR_BYTES)));

    let mut evidence = String::new();
    let mut frames = 0usize;
    let mut frame_bytes = 0usize;
    let mut relay_error: Option<String> = None;
    let mut protocol_failed = false;

    if let Some(stdout) = stdout {
        let mut reader = BufReader::new(stdout);
        loop {
            let next = match read_line_bounded(&mut reader, MAX_FRAME_BYTES) {
                Ok(next) => next,
                Err(_) => {
                    relay_error = Some(GENERIC_ERROR.to_string());
                    send_generic_error(&mut stdin);
                    break;
                }
            };
            let Some((bytes, overflow)) = next else {
                break;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let line = text.trim_end_matches(['\r', '\n']);
            if let Some(raw_body) = line.strip_prefix(MODEL_PREFIX) {
                frames += 1;
                frame_bytes = frame_bytes.saturating_add(bytes.len());
                if overflow
                    || frames > MAX_FRAMES
                    || frame_bytes > MAX_TOTAL_FRAME_BYTES
                    || raw_body.len() > MAX_FRAME_BYTES
                {
                    protocol_failed = true;
                    relay_error = Some(GENERIC_ERROR.to_string());
                    send_generic_error(&mut stdin);
                    break;
                }
                let body: Value = match serde_json::from_str(raw_body) {
                    Ok(body) => body,
                    Err(_) => {
                        protocol_failed = true;
                        relay_error = Some(GENERIC_ERROR.to_string());
                        send_generic_error(&mut stdin);
                        break;
                    }
                };
                if !body.is_object() || body.get("model").and_then(Value::as_str) != Some(MODEL_ID)
                {
                    protocol_failed = true;
                    relay_error = Some(GENERIC_ERROR.to_string());
                    send_generic_error(&mut stdin);
                    break;
                }
                let mut transient_round = 0u64;
                let streamed = loop {
                    let params = json!({
                        "swarmId": ids.swarm_id,
                        "memberId": ids.member_id,
                        "taskId": ids.task_id,
                        "leaseId": ids.lease_id,
                        "fencingToken": ids.fencing_token,
                        "memberSessionToken": ids.session_token,
                        // Each recovery attempt is independently auditable; a repeated key
                        // could replay the first failed Action Ledger entry instead.
                        "idempotencyKey": format!("model-{}-{}", ids.task_id, tango_swarm::util::uuid_v4()),
                        "body": body,
                    });
                    if lost() {
                        break None;
                    }
                    let mut result =
                        client.request_with_timeout("model.request", params.clone(), RELAY_TIMEOUT);
                    loop {
                        let Some(approval_id) = result.as_ref().err().and_then(pending_approval_id)
                        else {
                            break;
                        };
                        if lost()
                            || !wait_for_model_approval(client, ids.swarm_id, &approval_id, &lost)
                            || lost()
                        {
                            result = Err(RpcError::new(ErrorCode::Conflict, "approval unavailable"));
                            break;
                        }
                        result = client.request_with_timeout("model.request", params.clone(), RELAY_TIMEOUT);
                    }
                    if lost() {
                        break None;
                    }
                    match result {
                        Ok(value) => {
                            let status = value.get("status").and_then(Value::as_i64);
                            let sse = value.get("body").and_then(Value::as_str).map(str::to_string);
                            if status == Some(200) && sse.is_some() {
                                break sse;
                            }
                            if status.is_some_and(transient_model_status)
                                && transient_round < TRANSIENT_MODEL_RETRIES
                            {
                                transient_round += 1;
                                std::thread::sleep(Duration::from_millis(transient_backoff_ms(transient_round)));
                                continue;
                            }
                            relay_error = Some(if status.is_some_and(transient_model_status) {
                                format!("{GENERIC_ERROR} (model_upstream_unavailable)")
                            } else {
                                GENERIC_ERROR.to_string()
                            });
                            break None;
                        }
                        Err(error) => {
                            relay_error = Some(relay_rpc_error(&error));
                            break None;
                        }
                    }
                };
                let Some(sse) = streamed else {
                    if relay_error.is_none() {
                        relay_error = Some(GENERIC_ERROR.to_string());
                    }
                    send_generic_error(&mut stdin);
                    break;
                };
                let response = match serde_json::to_string(&json!({ "sse": sse })) {
                    Ok(mut line) => {
                        line.push('\n');
                        line
                    }
                    Err(_) => {
                        relay_error = Some(GENERIC_ERROR.to_string());
                        send_generic_error(&mut stdin);
                        break;
                    }
                };
                if response.len() > MAX_RESPONSE_BYTES || lost() {
                    relay_error = Some(GENERIC_ERROR.to_string());
                    send_generic_error(&mut stdin);
                    break;
                }
                let written = match stdin.as_mut() {
                    Some(writer) => write_response(writer, &response),
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "child stdin unavailable",
                    )),
                };
                if written.is_err() {
                    relay_error = Some(GENERIC_ERROR.to_string());
                    break;
                }
            } else {
                // Non-frame output is kept as evidence (frame lines are stripped above).
                if evidence.len() < MAX_EVIDENCE_BYTES {
                    let remaining = MAX_EVIDENCE_BYTES - evidence.len();
                    if text.len() <= remaining {
                        evidence.push_str(&text);
                    } else {
                        let mut end = remaining;
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        evidence.push_str(&text[..end]);
                    }
                }
            }
        }
    }

    // Close the child's stdin. On relay failure give the child a short bounded grace to
    // observe the generic error line and exit, then kill it; never wait forever on a stuck
    // child.
    drop(stdin);
    let status = if relay_error.is_some() || protocol_failed {
        let deadline = Instant::now() + RELAY_ERROR_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        break child.wait().ok();
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    let _ = child.kill();
                    break child.wait().ok();
                }
            }
        }
    } else {
        child.wait().ok()
    };
    let stderr = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let (exit_code, success) = match status {
        Some(status) => (status.code().unwrap_or(-1), status.success()),
        None => (-1, false),
    };
    Ok(RelayResult {
        stdout: evidence,
        stderr,
        exit_code,
        success,
        relay_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_model_defaults_to_relay_and_keeps_custom_models() {
        assert_eq!(resolve_model(None), (MODEL_ID.to_string(), true));
        assert_eq!(resolve_model(Some(MODEL_ID)), (MODEL_ID.to_string(), true));
        assert_eq!(
            resolve_model(Some("test/model")),
            ("test/model".to_string(), false)
        );
        assert_eq!(
            resolve_model(Some("openai/gpt-5")),
            ("openai/gpt-5".to_string(), false)
        );
    }

    #[test]
    fn sanitize_environment_clears_secrets_and_preserves_sandbox_temp() {
        let home = std::env::temp_dir().join("tango-swarm-agent-home-test");
        let mut cmd = Command::new("true");
        cmd.env("TANGO_SENTINEL_SECRET", "secret")
            .env("OPENAI_API_KEY", "sk-test")
            .env("TEMP", "/sandbox/temp")
            .env("TMP", "/sandbox/tmp");
        sanitize_agent_environment(&mut cmd, &home);
        let envs: std::collections::HashMap<OsString, OsString> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|v| (k.to_os_string(), v.to_os_string())))
            .collect();
        assert!(!envs.contains_key(&OsString::from("TANGO_SENTINEL_SECRET")));
        assert!(!envs.contains_key(&OsString::from("OPENAI_API_KEY")));
        // Sandbox-provided TEMP/TMP are preserved after the clear.
        assert_eq!(
            envs.get(&OsString::from("TEMP"))
                .map(|v| v.to_str().unwrap()),
            Some("/sandbox/temp")
        );
        assert_eq!(
            envs.get(&OsString::from("TMP"))
                .map(|v| v.to_str().unwrap()),
            Some("/sandbox/tmp")
        );
        for key in ["HOME", "USERPROFILE", "TANGO_HOME"] {
            assert_eq!(
                envs.get(&OsString::from(key)).map(|v| Path::new(v)),
                Some(home.as_path()),
                "{key} must point at the private agent home"
            );
        }
        if std::env::var_os("PATH").is_some() {
            assert!(envs.contains_key(&OsString::from("PATH")));
        }
    }

    #[test]
    fn transient_model_retries_are_bounded_and_only_cover_gateway_failures() {
        for status in [429, 502, 503, 504] {
            assert!(transient_model_status(status), "{status}");
        }
        for status in [400, 401, 403, 404, 422, 500] {
            assert!(!transient_model_status(status), "{status}");
        }
        let delays: Vec<u64> = (1..=TRANSIENT_MODEL_RETRIES)
            .map(transient_backoff_ms)
            .collect();
        assert_eq!(delays, vec![2_000, 5_000, 10_000]);
        assert!(TRANSIENT_MODEL_RETRIES >= 1 && TRANSIENT_MODEL_RETRIES <= 5);
    }

    #[test]
    fn rpc_failures_have_bounded_safe_reason_codes() {
        let missing = RpcError::new(ErrorCode::Conflict, "secret value is not available");
        assert_eq!(
            relay_rpc_error(&missing),
            "swarm model relay failed (model_secret_unavailable)"
        );
        let no_proxy = RpcError::new(ErrorCode::Conflict, "model proxy is not configured");
        assert_eq!(
            relay_rpc_error(&no_proxy),
            "swarm model relay failed (model_proxy_not_configured)"
        );
        let sensitive = RpcError::new(
            ErrorCode::Internal,
            "database failed near credential-shaped-private-text",
        );
        let rendered = relay_rpc_error(&sensitive);
        assert_eq!(rendered, "swarm model relay failed (model_request_rejected)");
        assert!(!rendered.contains("credential-shaped-private-text"));
    }

    #[test]
    fn bounded_line_reader_flags_oversized_lines_and_drains_them() {
        let data = format!("ok\n{}\nafter\n", "x".repeat(64));
        let mut reader = BufReader::new(std::io::Cursor::new(data.into_bytes()));
        let (first, overflow) = read_line_bounded(&mut reader, 16).unwrap().unwrap();
        assert_eq!(first, b"ok\n");
        assert!(!overflow);
        let (second, overflow) = read_line_bounded(&mut reader, 16).unwrap().unwrap();
        assert_eq!(second.len(), 16);
        assert!(overflow, "oversized line must be flagged and drained");
        let (third, overflow) = read_line_bounded(&mut reader, 16).unwrap().unwrap();
        assert_eq!(third, b"after\n");
        assert!(!overflow);
        assert!(read_line_bounded(&mut reader, 16).unwrap().is_none());
    }

    #[test]
    fn drain_bounded_keeps_only_the_prefix() {
        let input = std::io::Cursor::new(vec![b'a'; 100]);
        let kept = drain_bounded(input, 10);
        assert_eq!(kept, "aaaaaaaaaa");
    }
}
