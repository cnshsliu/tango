//! HTTP agents that honour http(s)_proxy and no_proxy the way Node's env proxy (undici
//! EnvHttpProxyAgent) does: lower-case wins, https falls back to the http proxy, no_proxy
//! entries are hosts, `.suffix`/`*.suffix` domains, `host:port`, or `*`.
use std::time::Duration;

fn var(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|n| std::env::var(n).ok())
        .find(|v| !v.trim().is_empty())
}

/// The proxy URL for `scheme`, before no_proxy is applied.
pub fn proxy_for_scheme(scheme: &str) -> Option<String> {
    let http = var(&["http_proxy", "HTTP_PROXY"]);
    match scheme {
        "https" => var(&["https_proxy", "HTTPS_PROXY"]).or(http),
        "http" => http,
        _ => None,
    }
}

/// Does `no_proxy` exempt host[:port]?
pub fn no_proxy_matches(no_proxy: &str, host: &str, port: u16) -> bool {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    for raw in no_proxy.split(|c: char| c == ',' || c.is_whitespace()) {
        let e = raw.trim().to_ascii_lowercase();
        if e.is_empty() {
            continue;
        }
        if e == "*" {
            return true;
        }
        let (name, eport) = match e.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') || h.ends_with(']') => (
                h.trim_start_matches('[').trim_end_matches(']').to_string(),
                p.parse::<u16>().ok(),
            ),
            _ => (
                e.trim_start_matches('[').trim_end_matches(']').to_string(),
                None,
            ),
        };
        if eport.is_some_and(|p| p != port) {
            continue;
        }
        let hit = if name.starts_with('.') || name.starts_with('*') {
            host.ends_with(name.trim_start_matches('*'))
        } else {
            host == name
        };
        if hit {
            return true;
        }
    }
    false
}

/// The proxy to use for this URL, or None for a direct connection.
pub fn proxy_for_url(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let p = proxy_for_scheme(u.scheme())?;
    let np = var(&["no_proxy", "NO_PROXY"]).unwrap_or_default();
    if no_proxy_matches(
        &np,
        u.host_str().unwrap_or(""),
        u.port_or_known_default().unwrap_or(0),
    ) {
        return None;
    }
    Some(p)
}

/// One agent per (proxy, timeouts), kept for the life of the process.
///
/// A `ureq::Agent` owns its connection pool, so an agent built per request means a fresh TCP
/// connection and TLS handshake for every request — and every handshake is a chance for a
/// gateway or a proxy to drop the connection ("unexpected end of file" mid-handshake, which is
/// what a busy endpoint does to a client that reconnects 50 times an hour instead of once).
/// Keyed by what an agent is configured with, so changing `https_proxy` at run time takes
/// effect: the next request builds a new agent for the new key.
pub fn shared_agent(url: &str, connect: Duration, read: Duration) -> ureq::Agent {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static POOL: OnceLock<Mutex<HashMap<String, ureq::Agent>>> = OnceLock::new();
    let proxy = proxy_for_url(url);
    let key = format!(
        "{}|{}|{}",
        proxy.as_deref().unwrap_or(""),
        connect.as_millis(),
        read.as_millis()
    );
    let mut pool = POOL
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pool.entry(key)
        .or_insert_with(|| {
            let mut b = ureq::AgentBuilder::new()
                .timeout_connect(connect)
                .timeout_read(read)
                .redirects(5);
            if let Some(p) = proxy.and_then(|p| ureq::Proxy::new(p).ok()) {
                b = b.proxy(p);
            }
            b.build()
        })
        .clone()
}

/// An agent for one request to `url`: proxy per env, the given timeouts, up to 5 redirects.
pub fn agent_for(url: &str, connect: Duration, read: Duration) -> ureq::AgentBuilder {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout_read(read)
        .redirects(5);
    if let Some(p) = proxy_for_url(url).and_then(|p| ureq::Proxy::new(p).ok()) {
        b = b.proxy(p);
    }
    b
}

/// Where the proxy setting comes from, credentials masked (doctor's "proxy" line).
pub fn proxy_status() -> String {
    const VARS: [&str; 4] = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"];
    let set: Vec<String> = VARS
        .iter()
        .filter_map(|k| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| format!("{k}={}", mask(&v)))
        })
        .collect();
    if set.is_empty() {
        return "off (no http(s)_proxy set)".into();
    }
    format!("native (rustls, no_proxy honoured) ({})", set.join(", "))
}

fn mask(u: &str) -> String {
    match url::Url::parse(u) {
        Ok(p) => {
            let host = match (p.host_str(), p.port()) {
                (Some(h), Some(port)) => format!("{h}:{port}"),
                (Some(h), None) => h.to_string(),
                _ => String::new(),
            };
            if !p.username().is_empty() || p.password().is_some() {
                format!("{}://***@{host}", p.scheme())
            } else {
                format!("{}://{host}", p.scheme())
            }
        }
        Err(_) => "set".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_proxy_rules() {
        assert!(no_proxy_matches("localhost,127.0.0.1", "127.0.0.1", 80));
        assert!(no_proxy_matches("*", "x.com", 443));
        assert!(no_proxy_matches(".corp.net", "a.corp.net", 443));
        assert!(no_proxy_matches("*.corp.net", "a.b.corp.net", 443));
        assert!(!no_proxy_matches("corp.net", "a.corp.net", 443));
        assert!(no_proxy_matches("corp.net", "CORP.net", 443));
        assert!(no_proxy_matches("h:8080", "h", 8080));
        assert!(!no_proxy_matches("h:8080", "h", 80));
        assert!(no_proxy_matches("[::1]", "[::1]", 80));
        assert!(!no_proxy_matches("", "x", 1));
        assert_eq!(mask("http://u:p@proxy:7890"), "http://***@proxy:7890");
        assert_eq!(mask("http://127.0.0.1:7890"), "http://127.0.0.1:7890");
    }
}
