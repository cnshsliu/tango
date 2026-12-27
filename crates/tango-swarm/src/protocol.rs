//! Versioned JSONL protocol frames, error codes, and framing helpers.
//!
//! Every message on the local IPC channel is one compact UTF-8 JSON object on
//! a single line terminated by `\n`. This module owns the exact wire shapes
//! shared by the runtime and its clients, plus bounded line framing that never
//! accumulates more than the configured maximum frame size.

use std::fmt;
use std::io::{BufRead, Write};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: u32 = 1;
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[PROTOCOL_VERSION];

/// Handshake must complete within this window, per the M0 runtime spec.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(2000);

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// Fixed error code set from the M0 runtime specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidRequest,
    Unauthenticated,
    UnsupportedProtocol,
    FrameTooLarge,
    NotFound,
    Conflict,
    Forbidden,
    Busy,
    ShuttingDown,
    Cancelled,
    Internal,
}

impl ErrorCode {
    /// Wire spelling of the error code.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "INVALID_REQUEST",
            ErrorCode::Unauthenticated => "UNAUTHENTICATED",
            ErrorCode::UnsupportedProtocol => "UNSUPPORTED_PROTOCOL",
            ErrorCode::FrameTooLarge => "FRAME_TOO_LARGE",
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::Conflict => "CONFLICT",
            ErrorCode::Forbidden => "FORBIDDEN",
            ErrorCode::Busy => "BUSY",
            ErrorCode::ShuttingDown => "SHUTTING_DOWN",
            ErrorCode::Cancelled => "CANCELLED",
            ErrorCode::Internal => "INTERNAL",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default = "empty_object")]
    pub details: Value,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: empty_object(),
        }
    }

    pub fn with_details(code: ErrorCode, message: impl Into<String>, details: Value) -> Self {
        Self {
            code,
            message: message.into(),
            details,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub protocol_version: u32,
    pub token: String,
    pub client: ClientInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloAck {
    pub protocol_version: u32,
    pub runtime_id: String,
    pub runtime_version: String,
    pub schema_version: i64,
    pub last_event_seq: u64,
    pub pid: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub method: String,
    #[serde(default = "empty_object")]
    pub params: Value,
}

/// RPC response. Construct with [`Response::ok`] or [`Response::err`] so the
/// `ok` flag always agrees with the presence of `result` or `error`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, error: RpcError) -> Self {
        Self {
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cancel {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventFrame {
    pub subscription_id: String,
    pub seq: u64,
    pub event_id: String,
    pub occurred_at_ms: i64,
    pub kind: String,
    #[serde(default = "empty_object")]
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamClosed {
    pub subscription_id: String,
    pub reason: String,
    pub last_delivered_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorFrame {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default = "empty_object")]
    pub details: Value,
}

impl From<RpcError> for ErrorFrame {
    fn from(error: RpcError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            details: error.details,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    Hello(Hello),
    HelloAck(HelloAck),
    Request(Request),
    Response(Response),
    Cancel(Cancel),
    Event(EventFrame),
    Ping,
    Pong,
    StreamClosed(StreamClosed),
    Error(ErrorFrame),
}

/// Negotiates the protocol major version.
pub fn negotiate_version(version: u32) -> Result<(), RpcError> {
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
        Ok(())
    } else {
        Err(RpcError::with_details(
            ErrorCode::UnsupportedProtocol,
            format!(
                "unsupported protocol version {version}; supported: {}",
                SUPPORTED_PROTOCOL_VERSIONS
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            serde_json::json!({ "supported": SUPPORTED_PROTOCOL_VERSIONS }),
        ))
    }
}

/// Compares two tokens without early exit on the first differing byte.
///
/// Empty tokens never match, even when both are empty.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verifies a presented authentication token against the expected one.
pub fn verify_token(expected: &str, presented: &str) -> Result<(), RpcError> {
    if constant_time_eq(expected.as_bytes(), presented.as_bytes()) {
        Ok(())
    } else {
        Err(RpcError::new(
            ErrorCode::Unauthenticated,
            "authentication failed",
        ))
    }
}

/// Ensures the first frame on a connection is `hello`; any other frame before
/// authentication is reported as `UNAUTHENTICATED`.
pub fn require_hello(frame: &Frame) -> Result<&Hello, RpcError> {
    match frame {
        Frame::Hello(hello) => Ok(hello),
        _ => Err(RpcError::new(
            ErrorCode::Unauthenticated,
            "handshake required",
        )),
    }
}

fn invalid_frame(message: impl Into<String>) -> RpcError {
    RpcError::invalid_request(message)
}

fn validate_response_map(map: &Map<String, Value>) -> Result<(), RpcError> {
    let ok = map
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid_frame("response requires a boolean ok field"))?;
    if ok {
        if map.contains_key("error") {
            return Err(invalid_frame("successful response must not include error"));
        }
        if !map.contains_key("result") {
            return Err(invalid_frame("successful response requires a result field"));
        }
    } else {
        if map.contains_key("result") {
            return Err(invalid_frame("error response must not include result"));
        }
        if !map.contains_key("error") {
            return Err(invalid_frame("error response requires an error field"));
        }
    }
    Ok(())
}

/// Decodes a single line (without its terminating `\n`) into a [`Frame`].
///
/// An optional trailing `\r` is stripped for CRLF compatibility. Unknown frame
/// types, missing or mistyped fields, blank lines, embedded raw newlines, and
/// malformed JSON all produce `INVALID_REQUEST`.
pub fn decode_line(line: &[u8]) -> Result<Frame, RpcError> {
    let mut body = line;
    if let Some(stripped) = body.strip_suffix(b"\r") {
        body = stripped;
    }
    if body.is_empty() || body.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(invalid_frame("empty frame"));
    }
    if body.contains(&b'\n') || body.contains(&b'\r') {
        return Err(invalid_frame("frames must not contain raw newlines"));
    }

    let value: Value =
        serde_json::from_slice(body).map_err(|_| invalid_frame("frame is not valid JSON"))?;
    let map = value
        .as_object()
        .ok_or_else(|| invalid_frame("frame must be a JSON object"))?;
    let kind = map
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_frame("frame requires a string type field"))?;

    match kind {
        // Unit variants carry no payload; unknown extra fields are ignored.
        "ping" => return Ok(Frame::Ping),
        "pong" => return Ok(Frame::Pong),
        "response" => validate_response_map(map)?,
        "hello" | "hello_ack" | "request" | "cancel" | "event" | "stream_closed" | "error" => {}
        _ => return Err(invalid_frame("unknown frame type")),
    }

    serde_json::from_value::<Frame>(value)
        .map_err(|_| invalid_frame("frame has missing or invalid fields"))
}

/// Decodes a line after rejecting anything longer than `max_bytes`.
///
/// The size check runs before JSON parsing so an oversized line is always
/// reported as `FRAME_TOO_LARGE`, never as a parse error.
pub fn decode_line_limited(line: &[u8], max_bytes: usize) -> Result<Frame, RpcError> {
    if line.len() > max_bytes {
        return Err(RpcError::new(
            ErrorCode::FrameTooLarge,
            "frame exceeds maximum size",
        ));
    }
    decode_line(line)
}

/// Errors returned by [`read_frame`].
#[derive(Debug)]
pub enum ReadError {
    Io(std::io::Error),
    /// The line exceeded the configured maximum frame size.
    Oversize,
    /// The line was read but could not be decoded as a valid frame.
    InvalidFrame(RpcError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Io(e) => write!(f, "i/o error reading frame: {e}"),
            ReadError::Oversize => f.write_str("frame exceeds maximum size"),
            ReadError::InvalidFrame(e) => write!(f, "invalid frame: {e}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ReadError {
    fn from(error: std::io::Error) -> Self {
        ReadError::Io(error)
    }
}

/// Errors returned by [`write_frame`].
#[derive(Debug)]
pub enum WriteError {
    Encode(String),
    /// The encoded frame exceeded the configured maximum frame size.
    Oversize,
    Io(std::io::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Encode(e) => write!(f, "failed to encode frame: {e}"),
            WriteError::Oversize => f.write_str("frame exceeds maximum size"),
            WriteError::Io(e) => write!(f, "i/o error writing frame: {e}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for WriteError {
    fn from(error: std::io::Error) -> Self {
        WriteError::Io(error)
    }
}

/// Reads one newline-delimited frame, bounded by `max_bytes`.
///
/// Returns `Ok(None)` on a clean EOF at a frame boundary. A partial line that
/// hits EOF without a newline is an invalid frame. The accumulation buffer
/// never grows past `max_bytes`: as soon as a newline-delimited line would be
/// larger (or more than `max_bytes` bytes arrive without a newline), this
/// returns [`ReadError::Oversize`] without buffering the rest of the line.
pub fn read_frame(reader: &mut impl BufRead, max_bytes: usize) -> Result<Option<Frame>, ReadError> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let (found_newline, consumed) = {
            let available = reader.fill_buf().map_err(ReadError::Io)?;
            if available.is_empty() {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err(ReadError::InvalidFrame(invalid_frame(
                    "unterminated frame at end of stream",
                )));
            }
            match available.iter().position(|&b| b == b'\n') {
                Some(pos) => {
                    let line = &available[..pos];
                    if buf.len() + line.len() > max_bytes {
                        return Err(ReadError::Oversize);
                    }
                    buf.extend_from_slice(line);
                    (true, pos + 1)
                }
                None => {
                    if buf.len() + available.len() > max_bytes {
                        return Err(ReadError::Oversize);
                    }
                    buf.extend_from_slice(available);
                    (false, available.len())
                }
            }
        };
        reader.consume(consumed);
        if found_newline {
            break;
        }
    }
    decode_line(&buf).map(Some).map_err(ReadError::InvalidFrame)
}

/// Writes one compact single-line JSON frame followed by `\n`.
///
/// The encoded line must fit in `max_bytes` (excluding the terminator);
/// otherwise nothing is written and [`WriteError::Oversize`] is returned.
/// Compact JSON never contains literal newline characters.
pub fn write_frame(
    writer: &mut impl Write,
    frame: &Frame,
    max_bytes: usize,
) -> Result<(), WriteError> {
    let json = serde_json::to_string(frame).map_err(|e| WriteError::Encode(e.to_string()))?;
    if json.len() > max_bytes {
        return Err(WriteError::Oversize);
    }
    debug_assert!(!json.contains('\n') && !json.contains('\r'));
    let mut line = Vec::with_capacity(json.len() + 1);
    line.extend_from_slice(json.as_bytes());
    line.push(b'\n');
    writer.write_all(&line).map_err(WriteError::Io)?;
    writer.flush().map_err(WriteError::Io)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufReader, Cursor};

    fn sample_request(id: &str) -> Frame {
        Frame::Request(Request {
            id: id.into(),
            method: "runtime.status".into(),
            params: json!({}),
        })
    }

    #[test]
    fn error_codes_use_exact_wire_spellings() {
        let cases = [
            (ErrorCode::InvalidRequest, "INVALID_REQUEST"),
            (ErrorCode::Unauthenticated, "UNAUTHENTICATED"),
            (ErrorCode::UnsupportedProtocol, "UNSUPPORTED_PROTOCOL"),
            (ErrorCode::FrameTooLarge, "FRAME_TOO_LARGE"),
            (ErrorCode::NotFound, "NOT_FOUND"),
            (ErrorCode::Conflict, "CONFLICT"),
            (ErrorCode::Busy, "BUSY"),
            (ErrorCode::ShuttingDown, "SHUTTING_DOWN"),
            (ErrorCode::Cancelled, "CANCELLED"),
            (ErrorCode::Internal, "INTERNAL"),
        ];
        for (code, wire) in cases {
            let s = serde_json::to_string(&code).unwrap();
            assert_eq!(s, format!("\"{wire}\""));
            let back: ErrorCode = serde_json::from_str(&s).unwrap();
            assert_eq!(back, code);
            assert_eq!(code.as_str(), wire);
        }
    }

    #[test]
    fn every_frame_variant_round_trips_with_wire_shape() {
        let frames = vec![
            Frame::Hello(Hello {
                protocol_version: 1,
                token: "abc".into(),
                client: ClientInfo {
                    name: "tango-tui".into(),
                    version: "0.3.0".into(),
                    pid: 12345,
                },
            }),
            Frame::HelloAck(HelloAck {
                protocol_version: 1,
                runtime_id: "rt-1".into(),
                runtime_version: "0.3.0".into(),
                schema_version: 1,
                last_event_seq: 42,
                pid: 1234,
                capabilities: vec!["events".into(), "backup".into()],
            }),
            sample_request("c-1"),
            Frame::Response(Response::ok("c-1", json!({"state": "running"}))),
            Frame::Response(Response::err(
                "c-2",
                RpcError::with_details(ErrorCode::Busy, "busy", json!({"job": "backup"})),
            )),
            Frame::Cancel(Cancel { id: "c-3".into() }),
            Frame::Event(EventFrame {
                subscription_id: "s-1".into(),
                seq: 43,
                event_id: "ev-1".into(),
                occurred_at_ms: 1_760_000_000_000,
                kind: "object.put".into(),
                payload: json!({"digest": "abc"}),
            }),
            Frame::Ping,
            Frame::Pong,
            Frame::StreamClosed(StreamClosed {
                subscription_id: "s-1".into(),
                reason: "lag".into(),
                last_delivered_seq: 7,
            }),
            Frame::Error(ErrorFrame {
                code: ErrorCode::Unauthenticated,
                message: "who".into(),
                details: json!({}),
            }),
        ];
        for frame in frames {
            let mut buf = Vec::new();
            write_frame(&mut buf, &frame, 4096).unwrap();
            let text = String::from_utf8_lossy(&buf).into_owned();
            assert!(text.ends_with('\n'));
            assert_eq!(text.matches('\n').count(), 1);
            let decoded = decode_line(&buf[..buf.len() - 1]).unwrap();
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn wire_shapes_are_camel_case_with_snake_type_tags() {
        let ack = Frame::HelloAck(HelloAck {
            protocol_version: 1,
            runtime_id: "rt".into(),
            runtime_version: "0.3.0".into(),
            schema_version: 1,
            last_event_seq: 9,
            pid: 10,
            capabilities: vec![],
        });
        let v = serde_json::to_value(&ack).unwrap();
        assert_eq!(v["type"], "hello_ack");
        assert_eq!(v["protocolVersion"], 1);
        assert_eq!(v["runtimeId"], "rt");
        assert_eq!(v["runtimeVersion"], "0.3.0");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["lastEventSeq"], 9);
        assert_eq!(v["pid"], 10);
        assert_eq!(v["capabilities"], json!([]));

        let ev = Frame::Event(EventFrame {
            subscription_id: "s-1".into(),
            seq: 2,
            event_id: "e".into(),
            occurred_at_ms: 5,
            kind: "task.created".into(),
            payload: json!({}),
        });
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "event");
        assert_eq!(v["subscriptionId"], "s-1");
        assert_eq!(v["eventId"], "e");
        assert_eq!(v["occurredAtMs"], 5);

        let closed = Frame::StreamClosed(StreamClosed {
            subscription_id: "s-1".into(),
            reason: "lag".into(),
            last_delivered_seq: 3,
        });
        let v = serde_json::to_value(&closed).unwrap();
        assert_eq!(v["type"], "stream_closed");
        assert_eq!(v["subscriptionId"], "s-1");
        assert_eq!(v["reason"], "lag");
        assert_eq!(v["lastDeliveredSeq"], 3);

        let err = Frame::Error(ErrorFrame {
            code: ErrorCode::FrameTooLarge,
            message: "too big".into(),
            details: json!({"limit": 10}),
        });
        let v = serde_json::to_value(&err).unwrap();
        assert_eq!(v["type"], "error");
        assert_eq!(v["code"], "FRAME_TOO_LARGE");
        assert_eq!(v["message"], "too big");
        assert_eq!(v["details"]["limit"], 10);

        assert_eq!(serde_json::to_value(Frame::Ping).unwrap()["type"], "ping");
        assert_eq!(serde_json::to_value(Frame::Pong).unwrap()["type"], "pong");
        assert_eq!(
            serde_json::to_value(Frame::Cancel(Cancel { id: "x".into() })).unwrap()["type"],
            "cancel"
        );
        assert_eq!(
            serde_json::to_value(&sample_request("r")).unwrap()["type"],
            "request"
        );
    }

    #[test]
    fn response_constructors_produce_exact_wire_shape() {
        let ok = serde_json::to_value(Frame::Response(Response::ok(
            "c-1",
            json!({"accepted": true}),
        )))
        .unwrap();
        assert_eq!(
            ok,
            json!({"type":"response","id":"c-1","ok":true,"result":{"accepted":true}})
        );

        let err = serde_json::to_value(Frame::Response(Response::err(
            "c-2",
            RpcError::with_details(ErrorCode::Busy, "busy", json!({})),
        )))
        .unwrap();
        assert_eq!(
            err,
            json!({
                "type":"response",
                "id":"c-2",
                "ok":false,
                "error":{"code":"BUSY","message":"busy","details":{}}
            })
        );
    }

    #[test]
    fn unknown_type_and_bad_fields_are_invalid_request() {
        for bad in [
            br#"{"type":"wat"}"#.as_slice(),
            br#"{"type":"hello"}"#,
            br#"{"type":"request","id":"1"}"#,
            br#"{"type":"request","id":1,"method":"m"}"#,
            br#"{"type":"request","id":"1","method":4}"#,
            br#"{"type":5}"#,
            br#"{}"#,
            b"[]",
            b"null",
            b"not json",
            b"",
            b"   ",
            br#"{"type":"response","id":"1","ok":true}"#,
            br#"{"type":"response","id":"1","ok":false}"#,
            br#"{"type":"response","id":"1","ok":true,"result":{},"error":{"code":"BUSY","message":"m"}}"#,
            br#"{"type":"response","id":"1","ok":false,"result":{},"error":{"code":"BUSY","message":"m"}}"#,
            br#"{"type":"response","id":"1","ok":"yes","result":{}}"#,
            br#"{"type":"error","code":"NOPE","message":"m"}"#,
            br#"{"type":"hello_ack","protocolVersion":1}"#,
        ] {
            let e = decode_line(bad).unwrap_err();
            assert_eq!(
                e.code,
                ErrorCode::InvalidRequest,
                "input: {}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn invalid_utf8_and_embedded_newlines_are_rejected() {
        assert_eq!(
            decode_line(&[0xff, 0xfe]).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            decode_line(b"{\"type\":\"ping\"}\n").unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            decode_line(b"{\"type\":\"ping\"}\rX").unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn crlf_and_unknown_fields_are_tolerated() {
        assert_eq!(decode_line(b"{\"type\":\"ping\"}\r").unwrap(), Frame::Ping);
        // Unknown fields are ignored for forward compatibility.
        assert_eq!(
            decode_line(br#"{"type":"ping","pad":"x"}"#).unwrap(),
            Frame::Ping
        );
        assert_eq!(
            decode_line(br#"{"type":"pong","extra":123}"#).unwrap(),
            Frame::Pong
        );
        let f =
            decode_line(br#"{"type":"request","id":"1","method":"m","params":{},"futureField":1}"#)
                .unwrap();
        match f {
            Frame::Request(r) => {
                assert_eq!(r.id, "1");
                assert_eq!(r.method, "m");
            }
            other => panic!("unexpected frame: {other:?}"),
        }
        let f = decode_line(
            br#"{"type":"response","id":"1","ok":true,"result":{"a":1},"futureField":1}"#,
        )
        .unwrap();
        assert!(matches!(f, Frame::Response(_)));
        // Partial params default to an empty object.
        let f = decode_line(br#"{"type":"request","id":"1","method":"m"}"#).unwrap();
        match f {
            Frame::Request(r) => assert_eq!(r.params, json!({})),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn frame_limit_is_enforced_before_parsing() {
        let line = format!("{{\"type\":\"ping\",\"pad\":\"{}\"}}", "x".repeat(200));
        assert_eq!(
            decode_line_limited(line.as_bytes(), 50).unwrap_err().code,
            ErrorCode::FrameTooLarge
        );
        // Even malformed input too large reports FRAME_TOO_LARGE first.
        assert_eq!(
            decode_line_limited(b"not json but very long", 5)
                .unwrap_err()
                .code,
            ErrorCode::FrameTooLarge
        );
        assert!(decode_line_limited(line.as_bytes(), line.len()).is_ok());
        assert_eq!(
            decode_line_limited(line.as_bytes(), line.len() - 1)
                .unwrap_err()
                .code,
            ErrorCode::FrameTooLarge
        );
    }

    #[test]
    fn negotiate_version_accepts_only_supported_versions() {
        assert!(negotiate_version(1).is_ok());
        for bad in [0u32, 2, 99] {
            let err = negotiate_version(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::UnsupportedProtocol);
            assert_eq!(err.details, json!({"supported": [1]}));
        }
    }

    #[test]
    fn constant_time_eq_and_verify_token() {
        assert!(constant_time_eq(b"abcd", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abce"));
        assert!(!constant_time_eq(b"abcd", b"abcde"));
        assert!(!constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"a", b"aa"));
        assert!(verify_token("secret", "secret").is_ok());
        assert_eq!(
            verify_token("secret", "secrex").unwrap_err().code,
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            verify_token("", "").unwrap_err().code,
            ErrorCode::Unauthenticated
        );
    }

    #[test]
    fn require_hello_rejects_non_hello_frames() {
        let hello = Frame::Hello(Hello {
            protocol_version: 1,
            token: "t".into(),
            client: ClientInfo {
                name: "c".into(),
                version: "1".into(),
                pid: 1,
            },
        });
        assert!(require_hello(&hello).is_ok());
        assert_eq!(
            require_hello(&Frame::Ping).unwrap_err().code,
            ErrorCode::Unauthenticated
        );
        assert_eq!(
            require_hello(&sample_request("1")).unwrap_err().code,
            ErrorCode::Unauthenticated
        );
    }

    #[test]
    fn read_frame_handles_multiple_frames_and_eof() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Frame::Ping, 4096).unwrap();
        write_frame(&mut buf, &sample_request("1"), 4096).unwrap();
        write_frame(&mut buf, &Frame::Pong, 4096).unwrap();
        let mut rd = BufReader::new(Cursor::new(buf));
        assert_eq!(read_frame(&mut rd, 4096).unwrap(), Some(Frame::Ping));
        assert!(matches!(
            read_frame(&mut rd, 4096).unwrap(),
            Some(Frame::Request(_))
        ));
        assert_eq!(read_frame(&mut rd, 4096).unwrap(), Some(Frame::Pong));
        assert!(read_frame(&mut rd, 4096).unwrap().is_none());
        assert!(read_frame(&mut rd, 4096).unwrap().is_none());
    }

    #[test]
    fn read_frame_strips_crlf_and_rejects_blank_and_bad_json() {
        let data = b"{\"type\":\"ping\"}\r\n\r\n{\"type\":\"pong\"}\n";
        let mut rd = Cursor::new(data.as_slice());
        assert_eq!(read_frame(&mut rd, 4096).unwrap(), Some(Frame::Ping));
        let err = read_frame(&mut rd, 4096).unwrap_err();
        assert!(
            matches!(&err, ReadError::InvalidFrame(e) if e.code == ErrorCode::InvalidRequest),
            "unexpected error: {err:?}"
        );
        assert_eq!(read_frame(&mut rd, 4096).unwrap(), Some(Frame::Pong));
        assert!(read_frame(&mut rd, 4096).unwrap().is_none());

        let mut rd = Cursor::new(b"not json\n".as_slice());
        let err = read_frame(&mut rd, 4096).unwrap_err();
        assert!(matches!(&err, ReadError::InvalidFrame(e) if e.code == ErrorCode::InvalidRequest));

        let mut rd = Cursor::new(b"{\"type\":\"wat\"}\n".as_slice());
        let err = read_frame(&mut rd, 4096).unwrap_err();
        assert!(matches!(&err, ReadError::InvalidFrame(e) if e.code == ErrorCode::InvalidRequest));
    }

    #[test]
    fn read_frame_eof_with_partial_line_is_invalid() {
        let mut rd = Cursor::new(b"{\"type\":\"ping\"}".as_slice());
        let err = read_frame(&mut rd, 4096).unwrap_err();
        assert!(
            matches!(&err, ReadError::InvalidFrame(e) if e.code == ErrorCode::InvalidRequest),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn read_frame_oversize_is_bounded_and_separate() {
        // Oversize with a newline.
        let line = format!("{{\"type\":\"ping\",\"pad\":\"{}\"}}\n", "x".repeat(200));
        let mut rd = Cursor::new(line.into_bytes());
        let err = read_frame(&mut rd, 50).unwrap_err();
        assert!(matches!(err, ReadError::Oversize), "got {err:?}");

        // Oversize without any newline: must return immediately, not buffer
        // the whole stream. 1 MiB of data with a tiny limit would be cheap to
        // allocate here, but the loop must stop as soon as the limit is hit.
        let huge = vec![b'x'; 1_048_576];
        let mut rd = Cursor::new(huge);
        let err = read_frame(&mut rd, 32).unwrap_err();
        assert!(matches!(err, ReadError::Oversize), "got {err:?}");

        // Boundary: exactly max bytes (excluding the newline) is accepted; one
        // more is Oversize.
        let exact = b"{\"type\":\"ping\"}\n";
        let line_len = exact.len() - 1;
        let mut rd = Cursor::new(exact.as_slice());
        assert_eq!(read_frame(&mut rd, line_len).unwrap(), Some(Frame::Ping));
        let mut rd = Cursor::new(exact.as_slice());
        assert!(matches!(
            read_frame(&mut rd, line_len - 1).unwrap_err(),
            ReadError::Oversize
        ));
    }

    #[test]
    fn write_frame_is_compact_single_line_and_enforces_limit() {
        let frame = Frame::Request(Request {
            id: "1".into(),
            method: "m".into(),
            params: json!({"text": "line1\nline2\r"}),
        });
        let mut buf = Vec::new();
        write_frame(&mut buf, &frame, 4096).unwrap();
        let text = String::from_utf8(buf.clone()).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(text.matches('\n').count(), 1);
        assert!(!text.contains('\r'));
        assert_eq!(decode_line(&buf[..buf.len() - 1]).unwrap(), frame);

        let exact_len = buf.len() - 1;
        let mut buf = Vec::new();
        write_frame(&mut buf, &frame, exact_len).unwrap();
        assert_eq!(buf.len(), exact_len + 1);

        let mut buf = Vec::new();
        let err = write_frame(&mut buf, &frame, exact_len - 1).unwrap_err();
        assert!(matches!(err, WriteError::Oversize), "got {err:?}");
        assert!(buf.is_empty(), "oversize write must not emit bytes");
    }

    #[test]
    fn read_and_write_errors_implement_expected_traits() {
        fn assert_traits<T: fmt::Debug + fmt::Display + std::error::Error + Send + Sync>() {}
        assert_traits::<ReadError>();
        assert_traits::<WriteError>();
        assert_traits::<RpcError>();

        let read_err = ReadError::InvalidFrame(RpcError::invalid_request("bad"));
        assert_eq!(read_err.to_string(), "invalid frame: INVALID_REQUEST: bad");
        assert_eq!(
            ReadError::Oversize.to_string(),
            "frame exceeds maximum size"
        );
        let io_err = std::io::Error::new(std::io::ErrorKind::Other, "boom");
        assert!(ReadError::Io(io_err).to_string().contains("boom"));
        assert_eq!(
            WriteError::Oversize.to_string(),
            "frame exceeds maximum size"
        );
        assert!(WriteError::Encode("x".into()).to_string().contains('x'));
    }

    #[test]
    fn read_frame_propagates_io_errors() {
        struct FailingReader;
        impl std::io::Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::Other, "nope"))
            }
        }
        let mut rd = BufReader::new(FailingReader);
        let err = read_frame(&mut rd, 4096).unwrap_err();
        assert!(matches!(err, ReadError::Io(_)), "got {err:?}");
        assert!(err.to_string().contains("nope"));
    }
}
