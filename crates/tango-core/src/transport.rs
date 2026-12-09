//! Model transport (models/util.ts postJson + sseLines + streamWithRetry, and the two
//! adapters' streamOnce): blocking ureq with retries, SSE folded incrementally so every
//! stream event reaches `on_event` as it arrives.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// How long the turn waits for the next SSE line before it looks at the interrupt flag. A line
/// is read on another thread (the socket read cannot be cut short): a model that keeps one line
/// going without a newline for minutes must not hold a Ctrl+C until the line ends.
const LINE_TICK: Duration = Duration::from_millis(100);

/// The SSE lines of a response, one message per line, read on their own thread: an empty line
/// is EOF, an `Err` the read error. The thread ends with the response; when the turn is
/// interrupted first, it is left to finish on its own (it holds the socket, nothing else).
fn read_lines<R: std::io::Read + Send + 'static>(
    reader: BufReader<R>,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = reader;
        loop {
            let mut raw = Vec::new();
            let next = match reader.read_until(b'\n', &mut raw) {
                Ok(0) => Ok(Vec::new()),
                Ok(_) => Ok(raw),
                Err(e) => Err(e),
            };
            if tx.send(next).is_err() {
                break;
            }
        }
    });
    rx
}

pub const DEFAULT_RETRIES: u64 = 10;
const RETRY_BASE_MS: u64 = 1000;
const RETRY_MAX_MS: u64 = 15_000;
const UNCLASSIFIED_RETRIES: u64 = 3;
const STREAM_IDLE_MS: u64 = 180_000;
const RETRY_STATUS: &[u16] = &[408, 409, 425, 429, 500, 502, 503, 504, 529];

pub const TANGO_UA: &str = concat!("tango/", "0.2.0");

/// A failure while streaming: message, retry class ("yes" | "no" | "maybe"), short reason.
#[derive(Debug, Clone)]
pub struct StreamFail {
    pub message: String,
    pub retry: &'static str,
    pub reason: String,
    /// BlockedError detail: the provider refused the content
    pub blocked: Option<String>,
    /// AbortError
    pub aborted: bool,
}

impl StreamFail {
    fn plain(message: String) -> Self {
        StreamFail {
            message,
            retry: "no",
            reason: String::new(),
            blocked: None,
            aborted: false,
        }
    }
    fn aborted() -> Self {
        StreamFail {
            message: "aborted".into(),
            retry: "no",
            reason: String::new(),
            blocked: None,
            aborted: true,
        }
    }
}

pub struct Request<'a> {
    pub spec: &'a Value,
    pub req: &'a Value,
    pub retries: Option<f64>,
    pub abort: Arc<AtomicBool>,
}

fn sleep_abortable(ms: u64, abort: &AtomicBool) -> Result<(), StreamFail> {
    let mut left = ms;
    while left > 0 {
        if abort.load(Ordering::Relaxed) {
            return Err(StreamFail::aborted());
        }
        let step = left.min(50);
        std::thread::sleep(Duration::from_millis(step));
        left -= step;
    }
    if abort.load(Ordering::Relaxed) {
        return Err(StreamFail::aborted());
    }
    Ok(())
}

/// Node-style error code for a transport failure (what describeNetError keys on).
fn net_code(e: &ureq::Transport) -> (String, Option<&'static str>) {
    use std::error::Error;
    let mut src: Option<&(dyn Error + 'static)> = e.source();
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            let code = match io.kind() {
                std::io::ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
                std::io::ErrorKind::ConnectionReset => Some("ECONNRESET"),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Some("ETIMEDOUT"),
                _ => None,
            };
            return (io.to_string(), code);
        }
        src = s.source();
    }
    let code = match e.kind() {
        ureq::ErrorKind::Dns => Some("ENOTFOUND"),
        ureq::ErrorKind::ConnectionFailed => Some("ECONNREFUSED"),
        _ => None,
    };
    (e.to_string(), code)
}

fn gave_up(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        format!(
            " (gave up after {n} {})",
            if n == 1 { "retry" } else { "retries" }
        )
    }
}

/// The error a non-retryable (or exhausted) HTTP status becomes (util.ts fail()).
fn fail(spec: &Value, url: &str, status: u16, body: &str, retried: u64) -> StreamFail {
    let id = spec["id"].as_str().unwrap_or("?");
    let text: String = body.chars().take(2000).collect();
    if let Some(b) = crate::modelutil::content_block_detail(&text) {
        return StreamFail {
            message: format!("{id}: content policy refusal ({b})"),
            retry: "no",
            reason: String::new(),
            blocked: Some(b),
            aborted: false,
        };
    }
    let env = crate::modelutil::key_env_name(spec);
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str().map(|h| match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
        })
        .unwrap_or_default();
    let after = gave_up(retried);
    let hint = if status == 401 || status == 403 {
        format!("\n{host} rejected the key {}. China and international accounts use different keys; check the key matches this endpoint.", env.map(|e| format!("from {e}")).unwrap_or_else(|| "set in apiKey".into()))
    } else if status >= 500 {
        format!("\nthe provider failed upstream{after}. Try again later, or switch with /model.")
    } else if status == 429 {
        format!("\nrate limited{after}. Wait a moment, or switch with /model.")
    } else {
        String::new()
    };
    StreamFail::plain(format!(
        "{}{hint}",
        crate::jsstr::trim(&format!("{id}: HTTP {status} {text}"))
    ))
}

/// POST JSON; retries network errors and RETRY_STATUS with backoff. Returns the 200 response.
pub fn post_json(
    spec: &Value,
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    r: &Request,
    on_retry: &mut dyn FnMut(Value),
) -> Result<ureq::Response, StreamFail> {
    let max = crate::modelutil::retry_count(spec, r.retries);
    let parsed = url::Url::parse(url).map_err(|e| {
        StreamFail::plain(format!(
            "{}: invalid URL {url}: {e}",
            spec["id"].as_str().unwrap_or("?")
        ))
    })?;
    let host = match parsed.port() {
        Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or("")),
        None => parsed.host_str().unwrap_or("").to_string(),
    };
    let agent = crate::net::agent_for(
        url,
        Duration::from_secs(30),
        Duration::from_millis(STREAM_IDLE_MS),
    )
    .build();
    let payload = serde_json::to_string(body).unwrap_or_default();
    let mut attempt: u64 = 0;
    loop {
        if r.abort.load(Ordering::Relaxed) {
            return Err(StreamFail::aborted());
        }
        let mut q = agent
            .post(url)
            .set("content-type", "application/json")
            .set("user-agent", TANGO_UA);
        for (k, v) in headers {
            q = q.set(k, v);
        }
        // send on a helper thread: until the response's first line arrives, send_string blocks
        // in ureq's read (up to the read timeout, 3 min) where no interrupt can reach it. The
        // wait gives way to an interrupt the way the stream does; an abandoned request ends on
        // its own at the timeout, and nothing waits for it.
        let (tx, rx) = mpsc::channel();
        let body = payload.clone();
        std::thread::spawn(move || {
            let _ = tx.send(q.send_string(&body));
        });
        let sent = loop {
            match rx.recv_timeout(LINE_TICK) {
                Ok(res) => break res,
                Err(mpsc::RecvTimeoutError::Timeout) if r.abort.load(Ordering::Relaxed) => {
                    return Err(StreamFail::aborted());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(StreamFail::plain(format!(
                        "{}: the request thread ended without an answer",
                        spec["id"].as_str().unwrap_or("?")
                    )));
                }
            }
        };
        let (reason, wait_hint) = match sent {
            Ok(res) => return Ok(res),
            Err(ureq::Error::Status(code, res)) => {
                if !RETRY_STATUS.contains(&code) || attempt >= max {
                    let text = res.into_string().unwrap_or_default();
                    return Err(fail(spec, url, code, &text, attempt));
                }
                let ra = crate::modelutil::retry_after_ms(res.header("retry-after"), now_ms());
                (format!("HTTP {code}"), ra)
            }
            Err(ureq::Error::Transport(t)) => {
                let (msg, code) = net_code(&t);
                let reason = crate::modelutil::describe_net_error(&msg, code);
                if attempt >= max {
                    return Err(StreamFail::plain(format!(
                        "{}: cannot reach {host}: {reason}{}",
                        spec["id"].as_str().unwrap_or("?"),
                        gave_up(attempt)
                    )));
                }
                (reason, None)
            }
        };
        let wait =
            wait_hint.unwrap_or_else(|| (RETRY_BASE_MS << attempt.min(20)).min(RETRY_MAX_MS));
        on_retry(json!({"attempt": attempt + 1, "max": max, "reason": reason, "delayMs": wait}));
        sleep_abortable(wait, &r.abort)?;
        attempt += 1;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

enum Fold {
    OpenAi(crate::openai::Folder),
    Anthropic(crate::anthropic::Folder),
}

impl Fold {
    fn feed(&mut self, data: &str) -> Result<Vec<Value>, String> {
        match self {
            Fold::OpenAi(f) => f.feed(data),
            Fold::Anthropic(f) => f.feed(data),
        }
    }
    fn ended(&self) -> bool {
        matches!(self, Fold::OpenAi(f) if f.ended)
    }
    fn api_error(&self) -> Option<(&'static str, String, Option<String>)> {
        match self {
            Fold::OpenAi(f) => f.api_error.clone(),
            Fold::Anthropic(f) => f.api_error.clone(),
        }
    }
    fn finish(&self) -> Result<Value, String> {
        match self {
            Fold::OpenAi(f) => Ok(f.finish()),
            Fold::Anthropic(f) => f.finish(),
        }
    }
}

/// One request: post, then fold the SSE body line by line. `started` flips at the first event.
fn stream_once(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
    on_retry: &mut dyn FnMut(Value),
    started: &mut bool,
) -> Result<Value, StreamFail> {
    let spec = r.spec;
    let base = spec["baseUrl"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
    let anthropic = spec["api"] == "anthropic-messages";
    let key = crate::config::resolve_api_key(spec).map_err(StreamFail::plain)?;
    let (url, headers, body, mut fold) = if anthropic {
        (
            format!("{base}/messages"),
            vec![
                ("x-api-key", key),
                ("anthropic-version", "2023-06-01".to_string()),
            ],
            crate::anthropic::request_body(spec, r.req),
            Fold::Anthropic(crate::anthropic::Folder::new(
                spec["id"].as_str().unwrap_or("?"),
            )),
        )
    } else {
        (
            format!("{base}/chat/completions"),
            vec![("authorization", format!("Bearer {key}"))],
            crate::openai::request_body(spec, r.req),
            Fold::OpenAi(crate::openai::Folder::new(spec)),
        )
    };
    let res = post_json(spec, &url, &headers, &body, r, on_retry)?;
    let lines = read_lines(BufReader::new(res.into_reader()));
    let mut handle = |line: &str, fold: &mut Fold, started: &mut bool| -> Result<(), StreamFail> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(());
        };
        match fold.feed(data.trim()) {
            Ok(evs) => {
                for ev in evs {
                    *started = true;
                    on_event(&ev);
                }
                Ok(())
            }
            Err(message) => Err(match fold.api_error() {
                Some((retry, reason, blocked)) => StreamFail {
                    message,
                    retry,
                    reason,
                    blocked,
                    aborted: false,
                },
                None => StreamFail::plain(message),
            }),
        }
    };
    loop {
        if r.abort.load(Ordering::Relaxed) {
            return Err(StreamFail::aborted());
        }
        // a tick at a time: a quiet socket yields Timeout, and the loop looks at the flag again
        let line = match lines.recv_timeout(LINE_TICK) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match line {
            Ok(raw) if raw.is_empty() => break,
            Ok(raw) => {
                let line = String::from_utf8_lossy(&raw);
                let line = line.strip_suffix('\n').unwrap_or(&line).to_string();
                if !raw.ends_with(b"\n") {
                    // the unterminated tail: sseLines trims it before matching
                    let t = crate::jsstr::trim(&line).to_string();
                    handle(&t, &mut fold, started)?;
                    break;
                }
                handle(&line, &mut fold, started)?;
                if fold.ended() {
                    break;
                }
            }
            Err(e) => {
                if r.abort.load(Ordering::Relaxed) {
                    return Err(StreamFail::aborted());
                }
                let timed_out = matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                );
                let reason = if timed_out {
                    format!("stream stalled: no data for {}s", STREAM_IDLE_MS / 1000)
                } else {
                    e.to_string()
                };
                if !timed_out {
                    return Err(StreamFail::plain(reason));
                }
                return Err(StreamFail {
                    message: reason.clone(),
                    retry: "yes",
                    reason,
                    blocked: None,
                    aborted: false,
                });
            }
        }
    }
    fold.finish().map_err(StreamFail::plain)
}

/// streamWithRetry: a failure before the first event is retried; after it, passed on.
pub fn stream(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
    on_retry: &mut dyn FnMut(Value),
) -> Result<Value, StreamFail> {
    let max = crate::modelutil::retry_count(r.spec, r.retries);
    let mut attempt: u64 = 0;
    loop {
        let mut started = false;
        match stream_once(r, on_event, on_retry, &mut started) {
            Ok(m) => return Ok(m),
            Err(mut e) => {
                if started
                    || r.abort.load(Ordering::Relaxed)
                    || e.aborted
                    || e.retry == "no"
                    || e.reason.is_empty()
                {
                    return Err(e);
                }
                let limit = if e.retry == "maybe" {
                    max.min(UNCLASSIFIED_RETRIES)
                } else {
                    max
                };
                if attempt >= limit {
                    e.message += &gave_up(attempt);
                    return Err(e);
                }
                let wait = (RETRY_BASE_MS << attempt.min(20)).min(RETRY_MAX_MS);
                on_retry(
                    json!({"attempt": attempt + 1, "max": limit, "reason": e.reason, "delayMs": wait}),
                );
                sleep_abortable(wait, &r.abort)?;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A model that takes the request and sends nothing back (the TUI's `connecting · ↓0`): an
    /// interrupt must end the wait for the response headers too, not only a stream under way.
    #[test]
    fn an_interrupt_ends_the_wait_for_a_response_that_never_starts() {
        let _guard = crate::ENV_MUTEX.lock().unwrap();
        let saved = std::env::var_os("NO_PROXY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // reads the whole request, then never answers: ureq waits for the status line
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in listener.incoming() {
                let Ok(mut s) = s else { break };
                let mut buf = [0u8; 65536];
                let mut seen = Vec::new();
                while let Ok(k) = s.read(&mut buf) {
                    if k == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..k]);
                    let t = String::from_utf8_lossy(&seen).into_owned();
                    if let Some(h) = t.find("\r\n\r\n") {
                        let len = t[..h].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        if seen.len() - h - 4 >= len {
                            break;
                        }
                    }
                }
                held.push(s);
            }
        });
        let abort = Arc::new(AtomicBool::new(false));
        let timer = abort.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            timer.store(true, Ordering::Relaxed);
        });
        let spec = json!({"id": "t/m", "api": "openai-completions", "baseUrl": format!("http://{addr}/v1"), "apiKey": "k", "retries": 0});
        let req = json!({"system": "s", "messages": [], "tools": []});
        let r = Request { spec: &spec, req: &req, retries: Some(0.0), abort: abort.clone() };
        let t0 = std::time::Instant::now();
        let out = stream(&r, &mut |_| {}, &mut |_| {});
        let elapsed = t0.elapsed();
        match saved {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        assert!(matches!(&out, Err(e) if e.aborted), "{out:?}");
        assert!(elapsed < Duration::from_secs(2), "the interrupt waited {elapsed:?} for headers");
    }

    /// A model that keeps one SSE line going a byte at a time: no newline arrives for seconds.
    #[test]
    fn an_interrupt_ends_a_stream_inside_an_unterminated_line() {
        let _guard = crate::ENV_MUTEX.lock().unwrap();
        let saved = std::env::var_os("NO_PROXY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 65536];
            loop {
                let Ok(k) = s.read(&mut buf) else { break };
                if k == 0 || String::from_utf8_lossy(&buf[..k]).contains("\r\n\r\n") {
                    break;
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
            let _ = s.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"");
            for _ in 0..40 {
                if s.write_all(b"x").is_err() {
                    return;
                }
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(150));
            }
            let _ = s.write_all(b"\"}}]}\n\ndata: [DONE]\n\n");
        });
        let abort = Arc::new(AtomicBool::new(false));
        let timer = abort.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            timer.store(true, Ordering::Relaxed);
        });
        let spec = json!({"id": "t/m", "api": "openai-completions", "baseUrl": format!("http://{addr}/v1"), "apiKey": "k", "retries": 0});
        let req = json!({"system": "s", "messages": [], "tools": []});
        let r = Request { spec: &spec, req: &req, retries: Some(0.0), abort: abort.clone() };
        let t0 = std::time::Instant::now();
        let out = stream(&r, &mut |_| {}, &mut |_| {});
        let elapsed = t0.elapsed();
        match saved {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        assert!(matches!(&out, Err(e) if e.aborted), "{out:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "the interrupt waited {elapsed:?} for the line to end"
        );
        // the fake model keeps its line going to the end on its own; nothing waits for it
        drop(server);
    }
}
