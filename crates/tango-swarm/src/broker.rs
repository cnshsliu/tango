//! Runtime-mediated outbound HTTP broker.
//!
//! Workers never receive long-lived credentials; they ask the Runtime to make
//! an HTTP request to a host explicitly allowed by the secret reference. The
//! broker injects the header inside the Runtime process and records an Action
//! Ledger entry without persisting the secret value or secret-bearing headers.

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug)]
pub struct HttpReply {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

impl fmt::Display for HttpReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {} ({} bytes)", self.status, self.body.len())
    }
}

pub struct HttpRequest<'a> {
    pub url: &'a str,
    pub method: &'a str,
    pub body: Option<&'a str>,
    pub header_name: &'a str,
    pub header_format: &'a str,
    pub secret_value: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub host_header: String,
}

pub fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "only plain http:// URLs are supported by the broker proxy".to_string())?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err("URL has no host".into());
    }
    if authority.contains('@') {
        return Err("credentials in URLs are not allowed".into());
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let (host, rest) = stripped
            .split_once(']')
            .ok_or_else(|| "invalid IPv6 host".to_string())?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port.parse::<u16>().map_err(|_| "invalid port".to_string())?,
            None => 80,
        };
        (host.to_string(), port)
    } else if let Some((host, port_text)) = authority.rsplit_once(':') {
        let port = port_text
            .parse::<u16>()
            .map_err(|_| "invalid port".to_string())?;
        (host.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err("invalid host".into());
    }
    let host_header = if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Ok(ParsedUrl {
        host,
        port,
        path: path.to_string(),
        host_header,
    })
}

pub fn host_allowed(allowed_hosts: &[String], parsed: &ParsedUrl) -> bool {
    allowed_hosts.iter().any(|entry| {
        let entry = entry.trim();
        entry == parsed.host
            || entry == parsed.host_header
            || (entry == parsed.host && parsed.port == 80)
    })
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub fn perform_http(request: &HttpRequest<'_>) -> Result<HttpReply, String> {
    let parsed = parse_http_url(request.url)?;
    let method = request.method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(format!("unsupported HTTP method {method}"));
    }
    let address = format!("{}:{}", parsed.host, parsed.port);
    let mut addrs = address
        .to_socket_addrs()
        .map_err(|e| format!("resolve {address}: {e}"))?;
    let sock = addrs
        .next()
        .ok_or_else(|| format!("no address for {address}"))?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(5))
        .map_err(|e| format!("connect {address}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let body = request.body.unwrap_or("");
    let injected = request
        .header_format
        .replace("{value}", request.secret_value);
    if injected.contains('\r') || injected.contains('\n') {
        return Err("injected header value must be single-line".into());
    }
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: */*\r\n",
        parsed.path, parsed.host_header
    );
    if !request.header_name.is_empty() && !request.secret_value.is_empty() {
        if request.header_name.contains(['\r', '\n', ':']) {
            return Err("invalid inject header name".into());
        }
        head.push_str(&format!("{}: {}\r\n", request.header_name, injected));
    }
    if !body.is_empty() || matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|e| format!("write request: {e}"))?;
    if !body.is_empty() {
        stream
            .write_all(body.as_bytes())
            .map_err(|e| format!("write body: {e}"))?;
    }
    stream.flush().map_err(|e| format!("flush: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > 1024 * 1024 {
                    return Err("response exceeds 1 MiB broker limit".into());
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err("response timed out".into())
            }
            Err(error) => return Err(format!("read response: {error}")),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response".to_string())?;
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "malformed HTTP status line".to_string())?;
    let mut content_type = String::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-type") {
                content_type = value.trim().to_string();
            }
        }
    }
    Ok(HttpReply {
        status,
        content_type,
        body: truncate(body, 64 * 1024),
    })
}
