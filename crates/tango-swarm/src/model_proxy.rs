//! Process-local model proxy for swarm workers.
//!
//! Workers never hold model-provider credentials. A worker process (or the
//! runtime on its behalf) hands this module a [`RequestData`] envelope over an
//! `mpsc` channel; the model proxy authorizes that envelope with a caller
//! supplied closure, validates the configured provider target and request
//! shape, forwards the JSON body to the provider over HTTP(S), streams the
//! response bytes (SSE) back to the consumer, and returns the complete raw
//! response bytes in [`ProxyResponse`].
//!
//! The wire contract between core-agent's stdio protocol and this module is
//! intentionally narrow:
//!
//! * stdin/stdout framing parses one JSON object into [`RequestData`] (via
//!   [`RequestData::from_json_bytes`] or serde) and sends it through an
//!   `mpsc` channel as a [`ProxyJob`], or uses [`ModelProxy`] directly.
//! * a [`ProxyJob`] carries optional incremental chunks ([`ProxyJob::chunks`])
//!   and always completes with a [`ProxyResponse`] whose `body` is the full
//!   upstream response payload (for SSE, the exact `data: ...\n\n` bytes with
//!   chunked transfer framing removed by the HTTP client).
//!
//! No runtime/engine wiring lives here yet; integration points are the public
//! types below.

use std::fmt;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum accepted size of one serialized request envelope.
pub const MAX_REQUEST_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_URL_BYTES: usize = 4096;
const MAX_PATH_BYTES: usize = 2048;
const MAX_HEADER_NAME_BYTES: usize = 128;
const MAX_HEADER_VALUE_BYTES: usize = 4096;
const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Errors produced by parsing, authorizing, validating, or proxying a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyErrorKind {
    InvalidRequest,
    Unauthorized,
    InvalidTarget,
    Upstream,
    ResponseTooLarge,
    Cancelled,
    Worker,
}

impl ProxyErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyErrorKind::InvalidRequest => "invalid_request",
            ProxyErrorKind::Unauthorized => "unauthorized",
            ProxyErrorKind::InvalidTarget => "invalid_target",
            ProxyErrorKind::Upstream => "upstream",
            ProxyErrorKind::ResponseTooLarge => "response_too_large",
            ProxyErrorKind::Cancelled => "cancelled",
            ProxyErrorKind::Worker => "worker",
        }
    }
}

impl fmt::Display for ProxyErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyError {
    pub kind: ProxyErrorKind,
    pub message: String,
}

impl ProxyError {
    pub fn new(kind: ProxyErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::InvalidRequest, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::Unauthorized, message)
    }

    pub fn invalid_target(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::InvalidTarget, message)
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::Upstream, message)
    }

    pub fn response_too_large(limit: usize) -> Self {
        Self::new(
            ProxyErrorKind::ResponseTooLarge,
            format!("upstream response exceeds {limit} bytes"),
        )
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::Cancelled, message)
    }

    pub fn worker(message: impl Into<String>) -> Self {
        Self::new(ProxyErrorKind::Worker, message)
    }
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ProxyError {}

/// Request envelope handed to the model proxy.
///
/// Field names are camelCase on the wire (`memberId`, `swarmId`, `taskId`,
/// `leaseId`, `fencingToken`, `body`), matching the runtime RPC vocabulary.
/// `body` is the upstream JSON request object (or a JSON string containing
/// one). Authorization decides whether these identifiers currently describe a
/// valid member/task/lease/fencing-token path; only structural checks live here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestData {
    #[serde(alias = "member_id")]
    pub member_id: String,
    #[serde(alias = "swarm_id")]
    pub swarm_id: String,
    #[serde(alias = "task_id")]
    pub task_id: String,
    #[serde(alias = "lease_id")]
    pub lease_id: String,
    #[serde(alias = "fencing_token")]
    pub fencing_token: i64,
    pub body: Value,
}

impl RequestData {
    /// Parse and structurally validate one request JSON document.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ProxyError> {
        if bytes.len() > MAX_REQUEST_JSON_BYTES {
            return Err(ProxyError::invalid_request(format!(
                "request JSON exceeds {MAX_REQUEST_JSON_BYTES} bytes"
            )));
        }
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|e| ProxyError::invalid_request(format!("request is not valid JSON: {e}")))?;
        Self::from_value(value)
    }

    /// Parse and structurally validate one request JSON string/line.
    pub fn from_json_str(text: &str) -> Result<Self, ProxyError> {
        Self::from_json_bytes(text.as_bytes())
    }

    /// Convert a JSON value into a structurally validated request.
    pub fn from_value(value: Value) -> Result<Self, ProxyError> {
        let request: Self = serde_json::from_value(value)
            .map_err(|e| ProxyError::invalid_request(format!("invalid request envelope: {e}")))?;
        request.validate_structure()?;
        Ok(request)
    }

    /// Structural validation independent of any lease/store lookup.
    pub fn validate_structure(&self) -> Result<(), ProxyError> {
        validate_identifier("memberId", &self.member_id)?;
        validate_identifier("swarmId", &self.swarm_id)?;
        validate_identifier("taskId", &self.task_id)?;
        validate_identifier("leaseId", &self.lease_id)?;
        if self.fencing_token <= 0 {
            return Err(ProxyError::invalid_request(
                "fencingToken must be a positive integer",
            ));
        }
        self.normalized_body()?;
        Ok(())
    }

    /// Return the upstream JSON object body.
    ///
    /// A JSON object is accepted directly; a string containing a JSON object
    /// is accepted for transports that embed the body as a string. Explicitly
    /// non-streaming bodies (`"stream": false`) are rejected because this
    /// proxy implements the streaming model path.
    pub fn normalized_body(&self) -> Result<Value, ProxyError> {
        normalize_body(&self.body)
    }
}

fn validate_identifier(label: &str, value: &str) -> Result<(), ProxyError> {
    if value.is_empty() {
        return Err(ProxyError::invalid_request(format!(
            "{label} must be a non-empty string"
        )));
    }
    if value.len() > MAX_IDENTIFIER_BYTES {
        return Err(ProxyError::invalid_request(format!(
            "{label} exceeds {MAX_IDENTIFIER_BYTES} bytes"
        )));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ProxyError::invalid_request(format!(
            "{label} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

fn normalize_body(body: &Value) -> Result<Value, ProxyError> {
    let value = match body {
        Value::Object(_) => body.clone(),
        Value::String(text) => serde_json::from_str::<Value>(text).map_err(|e| {
            ProxyError::invalid_request(format!("request body string is not valid JSON: {e}"))
        })?,
        _ => {
            return Err(ProxyError::invalid_request(
                "request body must be a JSON object or a JSON object string",
            ))
        }
    };
    let Value::Object(map) = &value else {
        return Err(ProxyError::invalid_request(
            "request body must be a JSON object",
        ));
    };
    if let Some(stream) = map.get("stream") {
        if stream != &Value::Bool(true) {
            return Err(ProxyError::invalid_request(
                "request body.stream must be true for the streaming model proxy",
            ));
        }
    }
    Ok(value)
}

/// Fully materialized upstream response.
///
/// `body` contains the complete upstream payload bytes. For an SSE provider
/// these are the concatenated event-stream bytes; [`ProxyJob::chunks`]
/// delivers the same bytes incrementally while the request is in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub retry_after_ms: Option<u64>,
    pub body: Vec<u8>,
}

impl ProxyResponse {
    pub fn body_text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Configured upstream model provider endpoint.
///
/// The target stores the exact validated URL (scheme, host, port, path and
/// optional query) plus fixed request headers such as `Authorization`. Header
/// values are redacted from `Debug`.
#[derive(Clone)]
pub struct ProviderTarget {
    url: String,
    headers: Vec<(String, String)>,
    connect_timeout: Duration,
    read_timeout: Duration,
    write_timeout: Duration,
    max_response_bytes: usize,
}

impl fmt::Debug for ProviderTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("ProviderTarget")
            .field("url", &self.url)
            .field("headers", &header_names)
            .field("connect_timeout", &self.connect_timeout)
            .field("read_timeout", &self.read_timeout)
            .field("write_timeout", &self.write_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl ProviderTarget {
    /// Create a target from a full provider endpoint URL.
    ///
    /// Remote targets must use HTTPS. Plaintext `http://` is only accepted for
    /// loopback hosts (`127.0.0.0/8`, `::1`, `localhost`).
    pub fn new(url: impl Into<String>) -> Result<Self, ProxyError> {
        let url = url.into();
        let parsed = parse_target_url(&url)?;
        Ok(Self {
            url: parsed.normalized_url(),
            headers: Vec::new(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        })
    }

    /// Add/replace an `Authorization: Bearer <token>` header.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Result<Self, ProxyError> {
        let token = token.into();
        if token.is_empty() || !token.is_ascii() || !token.chars().all(|c| c.is_ascii_graphic()) {
            return Err(ProxyError::invalid_target(
                "bearer token must be non-empty visible ASCII without whitespace",
            ));
        }
        self.set_header("Authorization", format!("Bearer {token}"))?;
        Ok(self)
    }

    /// Add/replace a fixed upstream header.
    pub fn with_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, ProxyError> {
        self.set_header(&name.into(), value.into())?;
        Ok(self)
    }

    pub fn with_timeouts(mut self, connect: Duration, read: Duration, write: Duration) -> Self {
        self.connect_timeout = connect;
        self.read_timeout = read;
        self.write_timeout = write;
        self
    }

    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    /// Derive a target at a different request path, preserving origin, headers,
    /// and limits. The path must be structural (absolute, no traversal).
    pub fn with_path(&self, path: &str) -> Result<Self, ProxyError> {
        if !path.starts_with('/') {
            return Err(ProxyError::invalid_target(
                "request path must start with '/'",
            ));
        }
        let (request_path, request_query) = match path.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (path, None),
        };
        validate_request_path(request_path)?;
        if let Some(query) = request_query {
            validate_query(query)?;
        }
        let parsed = parse_target_url(&self.url)?;
        let query = request_query.or(parsed.query.as_deref());
        let suffix = match query {
            Some(q) => format!("?{q}"),
            None => String::new(),
        };
        let url = format!(
            "{}://{}{}{}",
            parsed.scheme, parsed.host_header, request_path, suffix
        );
        let mut next = ProviderTarget::new(url)?;
        next.headers = self.headers.clone();
        next.connect_timeout = self.connect_timeout;
        next.read_timeout = self.read_timeout;
        next.write_timeout = self.write_timeout;
        next.max_response_bytes = self.max_response_bytes;
        Ok(next)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn set_header(&mut self, name: &str, value: String) -> Result<(), ProxyError> {
        validate_header_name(name)?;
        validate_header_value(&value)?;
        if is_reserved_header(name) {
            return Err(ProxyError::invalid_target(format!(
                "header {name} is managed by the model proxy"
            )));
        }
        self.headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value));
        Ok(())
    }

    fn has_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
    }
}

fn is_reserved_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "upgrade"
            | "expect"
            | "te"
            | "trailer"
            | "proxy-connection"
    )
}

fn validate_header_name(name: &str) -> Result<(), ProxyError> {
    if name.is_empty() || name.len() > MAX_HEADER_NAME_BYTES || !name.is_ascii() {
        return Err(ProxyError::invalid_target("invalid header name"));
    }
    let valid = name.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    });
    if !valid {
        return Err(ProxyError::invalid_target(format!(
            "invalid header name: {name:?}"
        )));
    }
    Ok(())
}

fn validate_header_value(value: &str) -> Result<(), ProxyError> {
    if value.len() > MAX_HEADER_VALUE_BYTES {
        return Err(ProxyError::invalid_target("header value too long"));
    }
    if value
        .chars()
        .any(|c| (c.is_control() && c != '\t') || !c.is_ascii())
    {
        return Err(ProxyError::invalid_target(
            "header value must be visible ASCII without CR/LF/control characters",
        ));
    }
    if value.trim() != value {
        return Err(ProxyError::invalid_target(
            "header value must not have leading or trailing whitespace",
        ));
    }
    Ok(())
}

/// Validate the structural shape of a provider request path.
///
/// Requires an absolute ASCII path beginning with `/`, rejects traversal
/// segments (`.`/`..`, including percent-encoded forms), encoded path
/// separators or NUL, control characters, backslashes, fragments, and empty
/// interior segments.
pub fn validate_request_path(path: &str) -> Result<(), ProxyError> {
    if path.is_empty() {
        return Err(ProxyError::invalid_target("request path must not be empty"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(ProxyError::invalid_target("request path is too long"));
    }
    if !path.starts_with('/') {
        return Err(ProxyError::invalid_target(
            "request path must be absolute and start with '/'",
        ));
    }
    if !path.is_ascii() {
        return Err(ProxyError::invalid_target("request path must be ASCII"));
    }
    if path
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '#' || c == '?')
    {
        return Err(ProxyError::invalid_target(
            "request path contains forbidden characters",
        ));
    }
    validate_percent_triplets(path)?;
    if path == "/" {
        return Ok(());
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    for (index, segment) in segments.iter().enumerate() {
        if segment.is_empty() {
            if index + 1 == segments.len() {
                // A single trailing slash is structural.
                continue;
            }
            return Err(ProxyError::invalid_target(
                "request path contains an empty segment",
            ));
        }
        let decoded = decode_percent_segment(segment)?;
        if decoded == b"." || decoded == b".." {
            return Err(ProxyError::invalid_target(
                "request path must not contain traversal segments",
            ));
        }
        if decoded
            .iter()
            .any(|b| *b == b'/' || *b == b'\\' || *b == 0 || b.is_ascii_control())
        {
            return Err(ProxyError::invalid_target(
                "request path contains an encoded separator or control byte",
            ));
        }
    }
    Ok(())
}

fn validate_percent_triplets(text: &str) -> Result<(), ProxyError> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(ProxyError::invalid_target(
                    "request path has malformed percent encoding",
                ));
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn decode_percent_segment(segment: &str) -> Result<Vec<u8>, ProxyError> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(ProxyError::invalid_target(
                    "request path has malformed percent encoding",
                ));
            }
            let hi = hex_value(bytes[i + 1])
                .ok_or_else(|| ProxyError::invalid_target("malformed percent encoding"))?;
            let lo = hex_value(bytes[i + 2])
                .ok_or_else(|| ProxyError::invalid_target("malformed percent encoding"))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_query(query: &str) -> Result<(), ProxyError> {
    if query.len() > MAX_PATH_BYTES {
        return Err(ProxyError::invalid_target("request query is too long"));
    }
    if !query.is_ascii() {
        return Err(ProxyError::invalid_target("request query must be ASCII"));
    }
    if query
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '#')
    {
        return Err(ProxyError::invalid_target(
            "request query contains forbidden characters",
        ));
    }
    validate_percent_triplets(query)
}

#[derive(Debug, Clone)]
struct ParsedTarget {
    scheme: String,
    host_header: String,
    path: String,
    query: Option<String>,
}

impl ParsedTarget {
    fn normalized_url(&self) -> String {
        match &self.query {
            Some(query) => format!(
                "{}://{}{}?{}",
                self.scheme, self.host_header, self.path, query
            ),
            None => format!("{}://{}{}", self.scheme, self.host_header, self.path),
        }
    }
}

fn parse_target_url(url: &str) -> Result<ParsedTarget, ProxyError> {
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return Err(ProxyError::invalid_target(
            "provider URL must be non-empty and bounded",
        ));
    }
    if !url.is_ascii() {
        return Err(ProxyError::invalid_target("provider URL must be ASCII"));
    }
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(ProxyError::invalid_target(
            "provider URL contains forbidden characters",
        ));
    }
    if url.contains('#') {
        return Err(ProxyError::invalid_target(
            "provider URL must not contain a fragment",
        ));
    }
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err(ProxyError::invalid_target(
            "provider URL must start with http:// or https://",
        ));
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    let authority_end = rest.find(|c| c == '/' || c == '?').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(ProxyError::invalid_target("provider URL has no host"));
    }
    if authority.contains('@') {
        return Err(ProxyError::invalid_target(
            "credentials in provider URLs are not allowed",
        ));
    }

    let (host, port, host_header_host) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some((literal, after)) = stripped.split_once(']') else {
            return Err(ProxyError::invalid_target(
                "invalid IPv6 host in provider URL",
            ));
        };
        let ipv6: Ipv6Addr = literal
            .parse()
            .map_err(|_| ProxyError::invalid_target("invalid IPv6 host in provider URL"))?;
        let port = if after.is_empty() {
            default_port
        } else if let Some(port_text) = after.strip_prefix(':') {
            parse_port(port_text)?
        } else {
            return Err(ProxyError::invalid_target(
                "invalid authority after IPv6 host",
            ));
        };
        let canonical = ipv6.to_string();
        (canonical.clone(), port, format!("[{canonical}]"))
    } else {
        if authority.contains('[')
            || authority.contains(']')
            || authority.contains(':') && authority.matches(':').count() > 1
        {
            return Err(ProxyError::invalid_target("invalid host in provider URL"));
        }
        let (raw_host, port) = if let Some((raw_host, port_text)) = authority.rsplit_once(':') {
            (raw_host, parse_port(port_text)?)
        } else {
            (authority, default_port)
        };
        if raw_host.is_empty() {
            return Err(ProxyError::invalid_target("provider URL has no host"));
        }
        let host = raw_host.to_ascii_lowercase();
        validate_host(&host)?;
        let host_clone = host.clone();
        (host, port, host_clone)
    };

    let host_header = if port == default_port {
        host_header_host
    } else {
        format!("{host_header_host}:{port}")
    };

    let path_and_query = if authority_end < rest.len() {
        &rest[authority_end..]
    } else {
        "/"
    };
    let (raw_path, raw_query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let path = if raw_path.is_empty() {
        "/".to_string()
    } else {
        raw_path.to_string()
    };
    validate_request_path(&path)?;
    if let Some(query) = raw_query {
        validate_query(query)?;
    }

    if scheme == "http" && !is_loopback_host(&host) {
        return Err(ProxyError::invalid_target(
            "plaintext http provider targets are only allowed for loopback hosts",
        ));
    }

    Ok(ParsedTarget {
        scheme: scheme.to_string(),
        host_header,
        path,
        query: raw_query.map(str::to_string),
    })
}

fn parse_port(text: &str) -> Result<u16, ProxyError> {
    let port: u16 = text
        .parse()
        .map_err(|_| ProxyError::invalid_target("invalid port in provider URL"))?;
    if port == 0 {
        return Err(ProxyError::invalid_target(
            "provider URL port must be non-zero",
        ));
    }
    Ok(port)
}

fn validate_host(host: &str) -> Result<(), ProxyError> {
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
    {
        return Err(ProxyError::invalid_target("invalid host in provider URL"));
    }
    if host
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
    {
        return Err(ProxyError::invalid_target("invalid host in provider URL"));
    }
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return ip.is_loopback();
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return ip.is_loopback();
    }
    false
}

/// Structurally validate a request and run the caller's authorization closure.
///
/// The closure is the integration seam for lease/fencing checks: it receives
/// the validated [`RequestData`] and returns `Ok(())` to allow the upstream
/// call, or an [`ProxyError`] (typically [`ProxyError::unauthorized`]) to deny
/// it. The provider is never contacted when authorization fails.
pub fn authorize_request<F>(request: &RequestData, authorize: F) -> Result<(), ProxyError>
where
    F: FnOnce(&RequestData) -> Result<(), ProxyError>,
{
    request.validate_structure()?;
    authorize(request)
}

/// Authorize a request and proxy its streaming body to the provider,
/// returning the complete upstream response bytes.
pub fn proxy_sse<F>(
    request: &RequestData,
    target: &ProviderTarget,
    authorize: F,
) -> Result<ProxyResponse, ProxyError>
where
    F: FnOnce(&RequestData) -> Result<(), ProxyError>,
{
    proxy_sse_with_callback(request, target, authorize, |_| Ok(()))
}

/// Like [`proxy_sse`], but also invokes `on_chunk` for every byte chunk as it
/// arrives from the upstream response.
///
/// The callback runs synchronously on the calling thread; returning an error
/// cancels the upstream read and is propagated to the caller. The complete
/// response payload is still accumulated (bounded by the target's
/// `max_response_bytes`) and returned on success.
pub fn proxy_sse_with_callback<F, C>(
    request: &RequestData,
    target: &ProviderTarget,
    authorize: F,
    mut on_chunk: C,
) -> Result<ProxyResponse, ProxyError>
where
    F: FnOnce(&RequestData) -> Result<(), ProxyError>,
    C: FnMut(&[u8]) -> Result<(), ProxyError>,
{
    authorize_request(request, authorize)?;
    let body = request.normalized_body()?;
    let serialized = serde_json::to_vec(&body)
        .map_err(|e| ProxyError::invalid_request(format!("serialize request body: {e}")))?;

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(target.connect_timeout)
        .timeout_read(target.read_timeout)
        .timeout_write(target.write_timeout)
        .redirects(0)
        .user_agent("tango-swarm-model-proxy/0.3")
        .build();
    let mut upstream = agent.request("POST", &target.url);
    for (name, value) in &target.headers {
        upstream = upstream.set(name, value);
    }
    if !target.has_header("accept") {
        upstream = upstream.set("Accept", "text/event-stream");
    }
    if !target.has_header("content-type") {
        upstream = upstream.set("Content-Type", "application/json");
    }

    let response = match upstream.send_bytes(&serialized) {
        Ok(response) => response,
        // Non-2xx statuses are valid responses to relay back to the caller.
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => {
            return Err(ProxyError::upstream(format!(
                "upstream request to {} failed: {error}",
                target.url
            )))
        }
    };

    let status = response.status();
    let content_type = response.header("content-type").map(str::to_string);
    let retry_after_ms = response
        .header("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| seconds.saturating_mul(1000));
    let mut reader = response.into_reader();
    let mut body = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(ProxyError::upstream(format!(
                    "read upstream response from {} failed: {error}",
                    target.url
                )))
            }
        };
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        if body.len().saturating_add(read) > target.max_response_bytes {
            return Err(ProxyError::response_too_large(target.max_response_bytes));
        }
        body.extend_from_slice(chunk);
        on_chunk(chunk)?;
    }

    Ok(ProxyResponse {
        status,
        content_type,
        retry_after_ms,
        body,
    })
}

/// One unit of work sent to the model proxy worker thread.
pub struct ProxyJob {
    pub request: RequestData,
    /// Optional incremental upstream chunks (forwarded as read).
    pub chunks: Option<mpsc::Sender<Vec<u8>>>,
    /// Final outcome, always sent unless the worker itself is gone.
    pub completion: mpsc::Sender<Result<ProxyResponse, ProxyError>>,
}

impl ProxyJob {
    /// Build a job that only reports the complete response.
    pub fn new(request: RequestData) -> (Self, PendingProxy) {
        let (completion, completion_rx) = mpsc::channel();
        (
            Self {
                request,
                chunks: None,
                completion,
            },
            PendingProxy {
                chunks: None,
                completion: completion_rx,
            },
        )
    }

    /// Build a job that forwards chunks and also reports the complete response.
    pub fn streaming(request: RequestData) -> (Self, PendingProxy) {
        let (completion, completion_rx) = mpsc::channel();
        let (chunks, chunks_rx) = mpsc::channel();
        (
            Self {
                request,
                chunks: Some(chunks),
                completion,
            },
            PendingProxy {
                chunks: Some(chunks_rx),
                completion: completion_rx,
            },
        )
    }
}

/// Caller-side handles for an in-flight [`ProxyJob`].
pub struct PendingProxy {
    pub chunks: Option<mpsc::Receiver<Vec<u8>>>,
    pub completion: mpsc::Receiver<Result<ProxyResponse, ProxyError>>,
}

impl PendingProxy {
    /// Wait for the complete response, draining and discarding any chunks if
    /// this is a streaming submission.
    pub fn wait(self) -> Result<ProxyResponse, ProxyError> {
        if let Some(chunks) = self.chunks {
            while chunks.recv().is_ok() {}
        }
        self.completion
            .recv()
            .unwrap_or_else(|_| Err(ProxyError::worker("model proxy worker stopped")))
    }
}

struct ActiveTracker {
    active: Mutex<usize>,
    idle: Condvar,
}

impl ActiveTracker {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
            idle: Condvar::new(),
        }
    }

    fn enter(&self) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        *active += 1;
    }

    fn leave(&self) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        *active = active.saturating_sub(1);
        if *active == 0 {
            self.idle.notify_all();
        }
    }

    fn wait_idle(&self) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        while *active > 0 {
            active = self.idle.wait(active).unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// Handle to the listener thread that accepts [`ProxyJob`]s from an `mpsc`
/// receiver. Dropping/closing the job sender ends the listener loop; call
/// [`ProxyWorker::wait`] to join the listener and all in-flight jobs.
pub struct ProxyWorker {
    join: Option<std::thread::JoinHandle<()>>,
    tracker: Arc<ActiveTracker>,
}

impl ProxyWorker {
    /// Join the listener thread and wait for every spawned job handler.
    pub fn wait(mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.tracker.wait_idle();
    }
}

/// Start the process-local model proxy worker thread.
///
/// The thread receives [`ProxyJob`]s through `jobs`; each job runs on its own
/// short-lived handler thread so a long SSE stream does not serialize other
/// members' requests. `authorize` is shared by all jobs and is called before
/// any upstream connection is opened.
pub fn spawn_proxy_worker<A>(
    target: ProviderTarget,
    jobs: mpsc::Receiver<ProxyJob>,
    authorize: A,
) -> Result<ProxyWorker, ProxyError>
where
    A: Fn(&RequestData) -> Result<(), ProxyError> + Send + Sync + 'static,
{
    let authorize: Arc<dyn Fn(&RequestData) -> Result<(), ProxyError> + Send + Sync> =
        Arc::new(authorize);
    let tracker = Arc::new(ActiveTracker::new());
    let listener_tracker = Arc::clone(&tracker);
    let join = std::thread::Builder::new()
        .name("tango-model-proxy".into())
        .spawn(move || {
            while let Ok(job) = jobs.recv() {
                let target = target.clone();
                let authorize = Arc::clone(&authorize);
                let job_tracker = Arc::clone(&listener_tracker);
                let fallback_completion = job.completion.clone();
                listener_tracker.enter();
                let spawned = std::thread::Builder::new()
                    .name("tango-model-proxy-job".into())
                    .spawn(move || {
                        let ProxyJob {
                            request,
                            chunks,
                            completion,
                        } = job;
                        let chunk_sender = chunks.clone();
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                proxy_sse_with_callback(
                                    &request,
                                    &target,
                                    |req| authorize(req),
                                    |chunk| match &chunk_sender {
                                        Some(sender) => sender.send(chunk.to_vec()).map_err(|_| {
                                            ProxyError::cancelled("stream consumer disconnected")
                                        }),
                                        None => Ok(()),
                                    },
                                )
                            }));
                        // Drop the chunk sender before signalling completion so
                        // consumers draining chunks observe channel closure first.
                        drop(chunks);
                        let result = match outcome {
                            Ok(result) => result,
                            Err(_) => Err(ProxyError::worker("model proxy job panicked")),
                        };
                        let _ = completion.send(result);
                        job_tracker.leave();
                    });
                if let Err(error) = spawned {
                    let _ = fallback_completion.send(Err(ProxyError::worker(format!(
                        "spawn model proxy job: {error}"
                    ))));
                    listener_tracker.leave();
                }
            }
        })
        .map_err(|error| ProxyError::worker(format!("spawn model proxy worker: {error}")))?;
    Ok(ProxyWorker {
        join: Some(join),
        tracker,
    })
}

/// Convenience handle owning the job channel and worker thread.
pub struct ModelProxy {
    sender: Option<mpsc::Sender<ProxyJob>>,
    worker: Option<ProxyWorker>,
}

impl ModelProxy {
    /// Start a model proxy worker with a shared authorization closure.
    pub fn start<A>(target: ProviderTarget, authorize: A) -> Result<Self, ProxyError>
    where
        A: Fn(&RequestData) -> Result<(), ProxyError> + Send + Sync + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let worker = spawn_proxy_worker(target, receiver, authorize)?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
        })
    }

    /// Submit a request that reports only the complete response.
    pub fn submit(&self, request: RequestData) -> Result<PendingProxy, ProxyError> {
        self.enqueue(request, false)
    }

    /// Submit a request that forwards response chunks and reports completion.
    pub fn submit_streaming(&self, request: RequestData) -> Result<PendingProxy, ProxyError> {
        self.enqueue(request, true)
    }

    /// Submit and block until the complete response is available.
    pub fn request(&self, request: RequestData) -> Result<ProxyResponse, ProxyError> {
        self.submit(request)?.wait()
    }

    fn enqueue(&self, request: RequestData, streaming: bool) -> Result<PendingProxy, ProxyError> {
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| ProxyError::worker("model proxy is shut down"))?;
        let (job, pending) = if streaming {
            ProxyJob::streaming(request)
        } else {
            ProxyJob::new(request)
        };
        sender
            .send(job)
            .map_err(|_| ProxyError::worker("model proxy worker stopped"))?;
        Ok(pending)
    }

    /// Close the job channel and wait for the worker and in-flight jobs.
    pub fn shutdown(mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            worker.wait();
        }
    }
}

impl Drop for ModelProxy {
    fn drop(&mut self) {
        self.sender.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_request() -> RequestData {
        RequestData {
            member_id: "m-1".into(),
            swarm_id: "s-1".into(),
            task_id: "t-1".into(),
            lease_id: "l-1".into(),
            fencing_token: 7,
            body: json!({"model": "m", "stream": true, "messages": []}),
        }
    }

    #[test]
    fn request_envelope_round_trips_and_validates_structure() {
        let request = sample_request();
        request.validate_structure().unwrap();
        let encoded = serde_json::to_string(&request).unwrap();
        assert!(encoded.contains("\"memberId\":\"m-1\""));
        let parsed = RequestData::from_json_str(&encoded).unwrap();
        assert_eq!(parsed, request);

        let string_body = RequestData {
            body: json!("{\"model\":\"m\",\"stream\":true}"),
            ..request.clone()
        };
        assert!(string_body.normalized_body().unwrap().is_object());

        let missing = RequestData::from_json_str("{}").unwrap_err();
        assert_eq!(missing.kind, ProxyErrorKind::InvalidRequest);

        for bad in [
            RequestData {
                member_id: String::new(),
                ..request.clone()
            },
            RequestData {
                swarm_id: "bad id".into(),
                ..request.clone()
            },
            RequestData {
                lease_id: "bad\nid".into(),
                ..request.clone()
            },
            RequestData {
                fencing_token: 0,
                ..request.clone()
            },
            RequestData {
                fencing_token: -3,
                ..request.clone()
            },
            RequestData {
                body: json!([1, 2]),
                ..request.clone()
            },
            RequestData {
                body: json!({"model": "m", "stream": false}),
                ..request.clone()
            },
        ] {
            assert_eq!(
                bad.validate_structure().unwrap_err().kind,
                ProxyErrorKind::InvalidRequest
            );
        }
    }

    #[test]
    fn provider_target_and_path_validation_rejects_unsafe_shapes() {
        let target = ProviderTarget::new("https://api.example.com/v1/chat/completions")
            .unwrap()
            .with_bearer_token("sk-secret-value")
            .unwrap()
            .with_header("X-Title", "tango")
            .unwrap();
        assert_eq!(target.url(), "https://api.example.com/v1/chat/completions");
        let debug = format!("{target:?}");
        assert!(!debug.contains("sk-secret-value"), "{debug}");
        assert!(debug.contains("Authorization"), "{debug}");

        let derived = target.with_path("/v1/messages").unwrap();
        assert_eq!(derived.url(), "https://api.example.com/v1/messages");
        assert!(format!("{derived:?}").contains("X-Title"));

        for bad_url in [
            "",
            "ftp://example.com/v1",
            "http://api.example.com/v1",
            "https://user:pass@api.example.com/v1",
            "https://api.example.com/v1/../admin",
            "https://api.example.com/v1/%2e%2e/admin",
            "https://api.example.com/v1/%2fadmin",
            "https://api.example.com/v1/%5cadmin",
            "https://api.example.com/v1//chat",
            "https://api.example.com/v1#frag",
            "https://api.example.com/v1\r\nX: y",
        ] {
            assert_eq!(
                ProviderTarget::new(bad_url).unwrap_err().kind,
                ProxyErrorKind::InvalidTarget,
                "{bad_url:?} should be rejected"
            );
        }
        for ok_url in [
            "http://127.0.0.1:8080/v1/chat",
            "http://localhost:9/v1",
            "http://[::1]:8080/v1",
            "https://api.example.com:8443/v1/chat?beta=true",
        ] {
            ProviderTarget::new(ok_url).unwrap();
        }

        for bad_path in [
            "",
            "v1/chat",
            "/v1/../chat",
            "/v1/./chat",
            "/v1\\chat",
            "/v1/chat?x=1",
        ] {
            assert!(validate_request_path(bad_path).is_err(), "{bad_path:?}");
        }
        assert!(validate_request_path("/").is_ok());
        assert!(validate_request_path("/v1/chat/completions").is_ok());
        assert!(validate_request_path("/v1/chat/").is_ok());

        assert!(target.clone().with_header("Host", "evil").is_err());
        assert!(target.clone().with_header("X-Test", "a\r\nb").is_err());
        assert!(target.clone().with_header("Bad Name", "x").is_err());
        assert!(target.with_bearer_token("sk bad").is_err());
    }
}
