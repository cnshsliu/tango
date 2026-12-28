//! Model transport (models/util.ts postJson + sseLines + streamWithRetry, and the two
//! adapters' streamOnce): blocking ureq with retries, SSE folded incrementally so every
//! stream event reaches `on_event` as it arrives.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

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
                // EOF: say so once and stop. Reading on would spin on `Ok(0)` at full speed
                // until the receiver is dropped.
                Ok(0) => {
                    let _ = tx.send(Ok(Vec::new()));
                    break;
                }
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

pub const DEFAULT_RETRIES: u64 = 3;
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
    /// The stream had already delivered a token. A retry or a model switch would repeat it.
    pub started: bool,
}

impl StreamFail {
    fn plain(message: String) -> Self {
        StreamFail {
            message,
            retry: "no",
            reason: String::new(),
            blocked: None,
            aborted: false,
            started: false,
        }
    }
    fn aborted() -> Self {
        StreamFail {
            message: "aborted".into(),
            retry: "no",
            reason: String::new(),
            blocked: None,
            aborted: true,
            started: false,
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

/// The `io::ErrorKind` underneath a transport failure, when there is one.
fn io_kind(e: &ureq::Transport) -> Option<std::io::ErrorKind> {
    use std::error::Error;
    let mut src: Option<&(dyn Error + 'static)> = e.source();
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            return Some(io.kind());
        }
        src = s.source();
    }
    None
}

/// Did the socket die on us (a connection that was already gone), rather than the endpoint
/// refusing or timing out? That is the signature of a reused connection the server has closed.
fn socket_died(e: &ureq::Transport) -> bool {
    matches!(
        io_kind(e),
        Some(
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
        )
    )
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
            started: false,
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
///
/// `attempt` is the caller's count of the retries this request has already spent: the body can
/// fail after the headers arrived, and that retry is made by [`stream`] — one request, one
/// budget, and "第 k/max 次重试" that counts up across both stages instead of restarting.
pub fn post_json(
    spec: &Value,
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    r: &Request,
    max: u64,
    attempt: &mut u64,
    on_retry: &mut dyn FnMut(Value),
    idle: Duration,
) -> Result<ureq::Response, StreamFail> {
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
    // The wall clock below is the primary idle guard; give the socket read a little more room
    // so a platform whose socket timeout is late (or silently absent) cannot turn a stall into
    // an hours-long wait. Both still end inside the same turn, and the wall clock wins first.
    let agent = crate::net::shared_agent(
        url,
        Duration::from_secs(30),
        idle.saturating_add(Duration::from_secs(60)),
    );
    let payload = serde_json::to_string(body).unwrap_or_default();
    // A pooled connection the server has since closed fails before one byte of the answer:
    // that is not a request that failed, it is a request that was never answered. Send it once
    // more on a connection of its own — no wait, no retry line, no budget — and let only a
    // second failure count.
    let mut pooled: Option<ureq::Agent> = Some(agent.clone());
    loop {
        if r.abort.load(Ordering::Relaxed) {
            return Err(StreamFail::aborted());
        }
        let mut q = pooled
            .as_ref()
            .unwrap_or(&agent)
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
        // A transport-level wall clock, independent of ureq's socket read timeout: a TLS
        // handshake, proxy, or socket implementation that silently parks must not hold a turn
        // for hours. This is the same idle budget the body gets; the outer `stream` loop
        // retries it like any other pre-response transport failure.
        let wait_started = Instant::now();
        let sent = loop {
            match rx.recv_timeout(LINE_TICK) {
                Ok(res) => break res,
                Err(mpsc::RecvTimeoutError::Timeout) if r.abort.load(Ordering::Relaxed) => {
                    return Err(StreamFail::aborted());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if wait_started.elapsed() >= idle {
                        let id = spec["id"].as_str().unwrap_or("?");
                        let secs = idle.as_secs_f64();
                        let reason = format!("no response after {}s", crate::serve::jsnum(secs));
                        return Err(StreamFail {
                            message: format!("{id}: {reason}"),
                            retry: "yes",
                            reason,
                            blocked: None,
                            aborted: false,
                            started: false,
                        });
                    }
                    continue;
                }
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
                if !RETRY_STATUS.contains(&code) || *attempt >= max {
                    let text = res.into_string().unwrap_or_default();
                    return Err(fail(spec, url, code, &text, *attempt));
                }
                let ra = crate::modelutil::retry_after_ms(res.header("retry-after"), now_ms());
                if crate::modelutil::billing_kind(spec) == crate::modelutil::BillingKind::Quota {
                    let text = res.into_string().unwrap_or_default();
                    if crate::modelutil::quota_exhausted(&format!("HTTP {code} {text}")) {
                        return Err(fail(spec, url, code, &text, *attempt));
                    }
                }
                (format!("HTTP {code}"), ra)
            }
            Err(ureq::Error::Transport(t)) => {
                if pooled.take().is_some() && socket_died(&t) {
                    // the first try's socket was already gone: again, at once. A failed
                    // connection never goes back into the pool, so this one is new. A refusal
                    // or a timeout is a real answer and takes the ordinary path.
                    continue;
                }
                let (msg, code) = net_code(&t);
                let reason = crate::modelutil::describe_net_error(&msg, code);
                if *attempt >= max {
                    return Err(StreamFail::plain(format!(
                        "{}: cannot reach {host}: {reason}{}",
                        spec["id"].as_str().unwrap_or("?"),
                        gave_up(*attempt)
                    )));
                }
                (reason, None)
            }
        };
        let wait =
            wait_hint.unwrap_or_else(|| (RETRY_BASE_MS << (*attempt).min(20)).min(RETRY_MAX_MS));
        on_retry(json!({"attempt": *attempt + 1, "max": max, "reason": reason, "delayMs": wait}));
        sleep_abortable(wait, &r.abort)?;
        *attempt += 1;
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

/// An abort keeps whatever the fold already has (text, thinking, a tool call). An empty
/// fold is still an abort error, so a turn that produced nothing stays the old empty stop.
fn take_aborted(fold: &Fold) -> Result<Value, StreamFail> {
    let Ok(mut msg) = fold.finish() else {
        return Err(StreamFail::aborted());
    };
    let kept = msg["content"].as_array().is_some_and(|c| {
        c.iter().any(|b| match b["type"].as_str().unwrap_or("") {
            "text" | "thinking" => !b["text"].as_str().unwrap_or("").is_empty(),
            "tool_call" => true,
            _ => false,
        })
    });
    if !kept {
        return Err(StreamFail::aborted());
    }
    msg["stopReason"] = json!("aborted");
    Ok(msg)
}

/// The hosts whose answer dies mid-stream on a transient upstream failure: they send HTTP 200,
/// stream a little, then send `{"code":"service_unavailable","message":"The model service is
/// temporarily unavailable. Please try again later.","type":"api_error"}` as an SSE event. The
/// half an answer on screen is worthless there, so the turn is worth sending again — and it is
/// safe to: `stream_once` builds a fresh folder per attempt and the session has stored nothing.
/// Any other host keeps the old rule (a started stream is not retried); `retryMidStream` in a
/// `models.json` row forces it either way.
fn mid_stream_retry(spec: &Value) -> bool {
    if let Some(on) = spec.get("retryMidStream").and_then(Value::as_bool) {
        return on;
    }
    let raw = spec["baseUrl"].as_str().unwrap_or("").trim();
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
    let host = hostport.split(':').next().unwrap_or("");
    matches!(
        host.to_ascii_lowercase().as_str(),
        "hub.tknet.ai" | "hub.ruaara.com"
    )
}

/// Aliyun Token Plan publishes one base path per protocol. The console's Anthropic
/// URL ends at `/apps/anthropic` because those clients append `/v1/messages`. Tango
/// appends `/messages` and `/chat/completions`, so the paths it must call are
/// `/apps/anthropic/v1` and `/compatible-mode/v1`. The retired
/// `token-plan.maas.qianwenaiapi.com` host is the Beijing Token Plan endpoint.
/// Other hosts, including Coding Plan and pay-as-you-go, are left as written.
fn aliyun_token_plan_base(api: &str, base_url: &str) -> Option<String> {
    let raw = base_url.trim();
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))?;
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
    let host = hostport.split(':').next().unwrap_or("");
    let host = if host.eq_ignore_ascii_case("token-plan.maas.qianwenaiapi.com") {
        "token-plan.cn-beijing.maas.aliyuncs.com".to_string()
    } else if host.to_ascii_lowercase().starts_with("token-plan.")
        && host.to_ascii_lowercase().ends_with(".maas.aliyuncs.com")
    {
        host.to_ascii_lowercase()
    } else {
        return None;
    };
    let path = if api == "anthropic-messages" {
        "/apps/anthropic/v1"
    } else {
        "/compatible-mode/v1"
    };
    Some(format!("https://{host}{path}"))
}

/// One request: post, then fold the SSE body line by line. `started` flips at the first event.
fn stream_once(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
    on_retry: &mut dyn FnMut(Value),
    started: &mut bool,
    attempt: &mut u64,
    idle: Duration,
) -> Result<Value, StreamFail> {
    let spec = r.spec;
    let written = spec["baseUrl"].as_str().unwrap_or("").trim_end_matches('/');
    let api = spec["api"].as_str().unwrap_or("");
    let base = aliyun_token_plan_base(api, written).unwrap_or_else(|| written.to_string());
    let anthropic = api == "anthropic-messages";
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
    let max = crate::modelutil::retry_count(spec, r.retries);
    let res = post_json(spec, &url, &headers, &body, r, max, attempt, on_retry, idle)?;
    let lines = read_lines(BufReader::new(res.into_reader()));
    let mut last_event = Instant::now();
    let mut handle = |line: &str, fold: &mut Fold, started: &mut bool| -> Result<bool, StreamFail> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        match fold.feed(data.trim()) {
            Ok(evs) => {
                let emitted = !evs.is_empty();
                for ev in evs {
                    *started = true;
                    on_event(&ev);
                }
                Ok(emitted)
            }
            Err(message) => Err(match fold.api_error() {
                Some((mut retry, reason, blocked)) => {
                    if crate::modelutil::billing_kind(spec) == crate::modelutil::BillingKind::Quota
                        && crate::modelutil::quota_exhausted(&message)
                    {
                        retry = "no";
                    }
                    StreamFail {
                        message,
                        retry,
                        reason,
                        blocked,
                        aborted: false,
                        started: false,
                    }
                }
                None => StreamFail::plain(message),
            }),
        }
    };
    loop {
        if r.abort.load(Ordering::Relaxed) {
            return take_aborted(&fold);
        }
        // A wall-clock stall check independent of socket readability: a gateway that sends
        // keepalive comments or trickles bytes without ever producing a model event must not
        // leave the turn waiting. Only an event folded from a data line resets this clock.
        if last_event.elapsed() >= idle {
            let id = spec["id"].as_str().unwrap_or("?");
            let secs = crate::serve::jsnum(idle.as_secs_f64());
            let reason = format!("stream stalled: no model event for {secs}s");
            return Err(StreamFail {
                message: format!("{id}: {reason}"),
                retry: "yes",
                reason,
                blocked: None,
                aborted: false,
                started: *started,
            });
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
                if handle(&line, &mut fold, started)? {
                    last_event = Instant::now();
                }
                if fold.ended() {
                    break;
                }
            }
            Err(e) => {
                if r.abort.load(Ordering::Relaxed) {
                    return take_aborted(&fold);
                }
                let timed_out = matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                );
                let reason = if timed_out {
                    format!(
                        "stream stalled: no data for {}s",
                        crate::serve::jsnum(idle.as_secs_f64())
                    )
                } else if e.kind() == std::io::ErrorKind::UnexpectedEof
                    || e.to_string().to_ascii_lowercase().contains("chunk")
                {
                    // the connection died mid-body: ureq's wording for this ("Error while
                    // decoding chunks") says nothing about what a person should do
                    "the connection closed mid-answer".to_string()
                } else {
                    e.to_string()
                };
                // before the first event nothing has been shown, so the request can simply be
                // sent again — that is what `started` is for, and `stream` checks it. After
                // one, the text is already on screen and a retry would repeat it.
                return Err(StreamFail {
                    message: reason.clone(),
                    retry: "yes",
                    reason,
                    blocked: None,
                    aborted: false,
                    started: *started,
                });
            }
        }
    }
    fold.finish().map_err(StreamFail::plain)
}

/// streamWithRetry: a failure before the first event is retried; after it, passed on — except on
/// the hubs that answer a transient failure mid-stream (see [`mid_stream_retry`]), where the
/// partial is discarded with a `reset` event and the request is made again.
pub fn stream(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
    on_retry: &mut dyn FnMut(Value),
) -> Result<Value, StreamFail> {
    stream_with_idle(r, on_event, on_retry, Duration::from_millis(STREAM_IDLE_MS))
}

fn stream_with_idle(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
    on_retry: &mut dyn FnMut(Value),
    idle: Duration,
) -> Result<Value, StreamFail> {
    if crate::swarm_model_stdio::enabled() {
        // all model calls go through the stdio protocol; no HTTP, no key lookup, no retries
        let _ = (on_retry, idle);
        return crate::swarm_model_stdio::stream(r, on_event);
    }
    let max = crate::modelutil::retry_count(r.spec, r.retries);
    let mid = mid_stream_retry(r.spec);
    let mut attempt: u64 = 0;
    loop {
        let mut started = false;
        match stream_once(r, on_event, on_retry, &mut started, &mut attempt, idle) {
            Ok(m) => return Ok(m),
            Err(mut e) => {
                // A started stream normally ends the turn: the text is already on screen and a
                // retry would repeat it. On a hub that answers `service_unavailable` part way
                // through, the half an answer is going nowhere, so it is discarded first and the
                // same rules (retryable class, a reason to show, not interrupted) decide.
                let discard_and_retry = mid
                    && started
                    && !e.aborted
                    && e.retry != "no"
                    && !e.reason.is_empty()
                    && !r.abort.load(Ordering::Relaxed);
                if (started && !discard_and_retry)
                    || r.abort.load(Ordering::Relaxed)
                    || e.aborted
                    || e.retry == "no"
                    || e.reason.is_empty()
                {
                    e.started = started && !e.aborted;
                    return Err(e);
                }
                let limit = if e.retry == "maybe" {
                    max.min(UNCLASSIFIED_RETRIES)
                } else {
                    max
                };
                // whatever the faces hold from this attempt is wrong now: say so before the
                // retry line, and before the give-up too, so a discarded partial never survives
                if started {
                    on_event(&json!({"type": "reset", "reason": e.reason.clone()}));
                }
                if attempt >= limit {
                    e.message += &gave_up(attempt);
                    e.started = started;
                    return Err(e);
                }
                let wait = (RETRY_BASE_MS << attempt.min(20)).min(RETRY_MAX_MS);
                on_retry(
                    json!({"attempt": attempt + 1, "max": limit, "reason": e.reason, "delayMs": wait}),
                );
                if let Err(mut ab) = sleep_abortable(wait, &r.abort) {
                    // interrupted while waiting to send again: the partial is already discarded,
                    // and the attempt that showed it is over
                    ab.started = false;
                    return Err(ab);
                }
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// The shape hub.tknet.ai uses when its upstream is away: HTTP 200, one real delta, then a
    /// transient `error` event, then the connection ends.
    fn flaky_body(error: Value) -> String {
        format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"choices": [{"delta": {"content": "part"}}]}),
            json!({"error": error})
        )
    }

    fn transient_error() -> Value {
        json!({
            "code": "service_unavailable",
            "message": "The model service is temporarily unavailable. Please try again later.",
            "type": "api_error",
        })
    }

    fn unclassified_error() -> Value {
        json!({"code": "weird", "message": "something odd", "type": "odd"})
    }

    fn call_all(spec: &Value) -> (Result<Value, StreamFail>, Vec<Value>, Vec<Value>) {
        let req = json!({"system": "s", "messages": [], "tools": []});
        let abort = Arc::new(AtomicBool::new(false));
        let r = Request { spec: &spec, req: &req, retries: None, abort };
        let mut events = Vec::new();
        let mut retries = Vec::new();
        let out = stream(
            &r,
            &mut |v| events.push(v.clone()),
            &mut |v| retries.push(v.clone()),
        );
        (out, events, retries)
    }

    #[test]
    fn mid_stream_retry_names_the_two_hubs() {
        assert!(mid_stream_retry(&json!({"baseUrl": "https://hub.tknet.ai/v1"})));
        assert!(mid_stream_retry(&json!({"baseUrl": "https://hub.ruaara.com/v1"})));
        // case, port and path do not matter; a lookalike host does
        assert!(mid_stream_retry(&json!({"baseUrl": "https://HUB.TKNET.AI:443/v1/"})));
        assert!(mid_stream_retry(&json!({"baseUrl": "hub.tknet.ai"})));
        assert!(!mid_stream_retry(&json!({"baseUrl": "https://tknet.ai/v1"})));
        assert!(!mid_stream_retry(&json!({"baseUrl": "https://hub.tknet.ai.evil.test/v1"})));
        assert!(!mid_stream_retry(&json!({"baseUrl": "https://api.openai.com/v1"})));
        assert!(!mid_stream_retry(&json!({})));
        // a models.json row can force it either way
        assert!(!mid_stream_retry(
            &json!({"baseUrl": "https://hub.tknet.ai/v1", "retryMidStream": false})
        ));
        assert!(mid_stream_retry(
            &json!({"baseUrl": "https://api.openai.com/v1", "retryMidStream": true})
        ));
        // a non-bool is not an override
        assert!(mid_stream_retry(
            &json!({"baseUrl": "https://hub.tknet.ai/v1", "retryMidStream": "off"})
        ));
    }

    /// The contract this feature is about: a hub that starts answering and then reports the model
    /// service away retries on its own, after telling every face to drop the partial.
    #[test]
    fn a_hub_retries_a_transient_error_after_its_first_event() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, _) = gateway(vec![Script::Flaky, Script::Answer]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k",
            "retries": 3, "retryMidStream": true,
        });
        let (out, events, retries) = call_all(&spec);
        let m = out.expect("the second attempt answered");
        assert_eq!(m["content"][0]["text"], "ok", "the retry regenerates: {m}");
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert_eq!(events.len(), 3, "partial, reset, answer: {events:?}");
        assert_eq!(events[0]["type"], "text");
        assert_eq!(events[1]["type"], "reset");
        assert_eq!(events[2]["type"], "text");
        assert_eq!(events[2]["delta"], "ok");
        let reason = events[1]["reason"].as_str().unwrap_or("").to_string();
        assert!(
            reason.contains("unavailable") && reason.contains("api_error"),
            "{reason}"
        );
        std::env::remove_var("NO_PROXY");
    }

    /// Any other host keeps the old contract: once a token has been shown the turn is not sent
    /// again, and no reset event is invented for it.
    #[test]
    fn another_host_still_does_not_retry_once_the_stream_started() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Flaky, Script::Answer]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k", "retries": 3,
        });
        let (out, events, retries) = call_all(&spec);
        let e = match out {
            Err(e) => e,
            Ok(m) => panic!("a plain host must not retry a started stream: {m}"),
        };
        assert!(e.started, "the partial was shown: failover stays suppressed");
        assert!(e.message.contains("service_unavailable"), "{}", e.message);
        assert!(retries.is_empty(), "{retries:?}");
        assert_eq!(events.len(), 1, "no reset for a host that does not retry: {events:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "one request, no second attempt");
        std::env::remove_var("NO_PROXY");
    }

    /// When the hub's budget runs out mid-stream, the partial is discarded all the same (the
    /// error frame follows it) and the failure still says it had already started.
    #[test]
    fn a_hub_that_keeps_failing_resets_and_gives_up_as_a_started_stream() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, _) = gateway(vec![Script::Flaky; 6]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k",
            "retries": 1, "retryMidStream": true,
        });
        let (out, events, retries) = call_all(&spec);
        let e = match out {
            Err(e) => e,
            Ok(m) => panic!("the hub never answered: {m}"),
        };
        assert!(e.message.contains("gave up after 1 retry"), "{}", e.message);
        assert!(e.started, "a discarded partial is still a started stream");
        assert_eq!(retries.len(), 1, "{retries:?}");
        let resets = events.iter().filter(|e| e["type"] == "reset").count();
        assert_eq!(resets, 2, "one before the retry, one at the give-up: {events:?}");
        std::env::remove_var("NO_PROXY");
    }

    /// A connection that dies after the first event is the same class of failure as the hub's
    /// `service_unavailable` event: the gate retries it and resets the partial first.
    #[test]
    fn a_mid_stream_cut_is_retried_after_a_reset() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, _) = gateway(vec![Script::CutMid, Script::Answer]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k",
            "retries": 3, "retryMidStream": true,
        });
        let (out, events, retries) = call_all(&spec);
        let m = out.expect("the second attempt answered");
        assert_eq!(m["content"][0]["text"], "ok", "{m}");
        assert_eq!(retries.len(), 1, "{retries:?}");
        // the IO failure is retry:"yes", so getting here at all proves it passed the gate
        let retry = &retries[0];
        assert_eq!(retry["reason"], "the connection closed mid-answer", "{retry}");
        assert_eq!(retry["attempt"], 1, "{retry}");
        assert_eq!(events.len(), 3, "partial, reset, answer: {events:?}");
        assert_eq!(events[0]["type"], "text");
        assert_eq!(events[1]["type"], "reset");
        assert_eq!(events[2]["type"], "text");
        assert_eq!(events[2]["delta"], "ok");
        std::env::remove_var("NO_PROXY");
    }

    /// A mid-stream error the classifier cannot place ("maybe") keeps the unclassified cap:
    /// min(max, UNCLASSIFIED_RETRIES = 3), never the full retry budget.
    #[test]
    fn a_mid_stream_maybe_error_keeps_the_unclassified_cap() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::FlakyMaybe; 8]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k",
            "retries": 5, "retryMidStream": true,
        });
        let (out, events, retries) = call_all(&spec);
        let e = match out {
            Err(e) => e,
            Ok(m) => panic!("the hub never answered: {m}"),
        };
        assert!(
            e.message.contains("gave up after 3 retries"),
            "{}",
            e.message
        );
        assert_eq!(retries.len(), 3, "capped at UNCLASSIFIED_RETRIES: {retries:?}");
        assert!(retries.iter().all(|r| r["max"] == 3), "{retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 4, "one attempt plus 3 retries");
        let resets = events.iter().filter(|e| e["type"] == "reset").count();
        assert_eq!(resets, 4, "one before each retry and one at the give-up: {events:?}");
        std::env::remove_var("NO_PROXY");
    }

    /// An interrupt during the backoff sleep after a mid-stream reset stops the retry: the
    /// partial is already discarded, the error is an abort, and nothing restarts the stream.
    #[test]
    fn an_interrupt_during_the_mid_stream_backoff_stops_the_retry() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Flaky, Script::Answer]);
        let spec = json!({
            "id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k",
            "retries": 3, "retryMidStream": true,
        });
        let req = json!({"system": "s", "messages": [], "tools": []});
        let abort = Arc::new(AtomicBool::new(false));
        let r = Request { spec: &spec, req: &req, retries: None, abort: abort.clone() };
        let mut events = Vec::new();
        let mut retries = Vec::new();
        let flag = abort.clone();
        let t0 = std::time::Instant::now();
        let out = stream(
            &r,
            &mut |v| events.push(v.clone()),
            &mut |v| {
                retries.push(v.clone());
                flag.store(true, Ordering::Relaxed);
            },
        );
        let elapsed = t0.elapsed();
        let e = match out {
            Err(e) => e,
            Ok(m) => panic!("an abort must not return an answer: {m}"),
        };
        assert!(e.aborted, "{e:?}");
        assert!(!e.started, "the discarded attempt is not a started stream: {e:?}");
        assert_eq!(events.len(), 2, "partial, reset: {events:?}");
        assert_eq!(events[1]["type"], "reset");
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "the second attempt never went out");
        assert!(elapsed < Duration::from_secs(1), "the abort waited {elapsed:?}");
        std::env::remove_var("NO_PROXY");
    }

    #[test]
    fn aliyun_token_plan_uses_the_protocol_base() {
        let openai = "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1";
        let anthropic = "https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic/v1";
        assert_eq!(
            aliyun_token_plan_base("openai-completions", openai).as_deref(),
            Some(openai)
        );
        // The console URL stops at /apps/anthropic; tango appends /messages, so /v1 is required.
        assert_eq!(
            aliyun_token_plan_base(
                "anthropic-messages",
                "https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic"
            )
            .as_deref(),
            Some(anthropic)
        );
        assert_eq!(
            aliyun_token_plan_base("anthropic-messages", openai).as_deref(),
            Some(anthropic)
        );
        assert_eq!(
            aliyun_token_plan_base(
                "openai-completions",
                "https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1"
            )
            .as_deref(),
            Some(openai)
        );
        assert_eq!(
            aliyun_token_plan_base(
                "anthropic-messages",
                "https://token-plan.ap-southeast-1.maas.aliyuncs.com/v1"
            )
            .as_deref(),
            Some("https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1")
        );
        assert!(aliyun_token_plan_base(
            "openai-completions",
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        )
        .is_none());
        assert!(aliyun_token_plan_base(
            "openai-completions",
            "https://coding.dashscope.aliyuncs.com/v1"
        )
        .is_none());
    }

    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    /// A gateway with a script: what the n-th *connection* does (`Close`, `Cut`, `Answer`), and
    /// how many connections it accepted in all. A connection it answers on stays open for the
    /// next request, as a keep-alive server's would.
    #[derive(Clone, Copy, Debug)]
    enum Script {
        Close,      // hang up before the status line
        Cut,        // 200 and chunked headers, then nothing: the body dies before its first event
        CutMid,     // 200, one event, then the connection dies mid-body
        Flaky,      // 200, one event, then a transient error event: the body dies mid-answer
        FlakyMaybe, // 200, one event, then an error the classifier cannot place
        Quota429,   // 429 with an explicit insufficient_quota body
        Rate429,    // ordinary 429 with no exhaustion evidence
        QuotaEvent, // 200 with an insufficient_quota stream error before any model event
        RateEvent,  // 200 with an ordinary 429 stream error before any model event
        Answer,     // a complete answer
    }

    fn gateway(script: Vec<Script>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let Ok(mut s) = s else { break };
                let n = count.fetch_add(1, Ordering::SeqCst);
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                loop {
                    if !read_request(&mut s) {
                        break;
                    }
                    match script.get(n).copied().unwrap_or(Script::Answer) {
                        Script::Close => break,
                        Script::Flaky | Script::FlakyMaybe => {
                            let error = if matches!(script.get(n), Some(Script::FlakyMaybe)) {
                                unclassified_error()
                            } else {
                                transient_error()
                            };
                            let body = flaky_body(error);
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = s.flush();
                            break;
                        }
                        Script::Quota429 | Script::Rate429 => {
                            let body = if matches!(script.get(n), Some(Script::Quota429)) {
                                "{\"error\":{\"code\":\"insufficient_quota\",\"message\":\"quota exhausted\"}}"
                            } else {
                                "{\"error\":{\"code\":\"rate_limit\",\"message\":\"too many requests\"}}"
                            };
                            let _ = write!(
                                s,
                                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = s.flush();
                            break;
                        }
                        Script::QuotaEvent | Script::RateEvent => {
                            let body = if matches!(script.get(n), Some(Script::QuotaEvent)) {
                                "data: {\"error\":{\"code\":429,\"message\":\"insufficient_quota\"}}\n\n"
                            } else {
                                "data: {\"error\":{\"code\":429,\"message\":\"too many requests\"}}\n\n"
                            };
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = s.flush();
                            break;
                        }
                        Script::Cut => {
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n"
                            );
                            let _ = s.flush();
                            break;
                        }
                        Script::CutMid => {
                            let ev = format!(
                                "data: {}\n\n",
                                json!({"choices": [{"delta": {"content": "part"}}]})
                            );
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{ev}\r\n",
                                ev.len()
                            );
                            let _ = s.flush();
                            break;
                        }
                        Script::Answer => {
                            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                            let _ = write!(
                                s,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = s.flush();
                        }
                    }
                }
            }
        });
        (format!("http://{addr}/v1"), accepted)
    }

    /// One request off `s` (headers and body); false at EOF or a timeout.
    fn read_request<R: Read>(s: &mut R) -> bool {
        let mut buf = [0u8; 65536];
        let mut seen = Vec::new();
        loop {
            let k = match s.read(&mut buf) {
                Ok(0) | Err(_) => return false,
                Ok(k) => k,
            };
            seen.extend_from_slice(&buf[..k]);
            let t = String::from_utf8_lossy(&seen).into_owned();
            if let Some(h) = t.find("\r\n\r\n") {
                let len = t[..h]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if seen.len() - h - 4 >= len {
                    return true;
                }
            }
        }
    }

    fn call_spec(spec: Value) -> (Result<Value, StreamFail>, Vec<Value>, usize) {
        let req = json!({"system": "s", "messages": [], "tools": []});
        let abort = Arc::new(AtomicBool::new(false));
        let r = Request { spec: &spec, req: &req, retries: None, abort };
        let mut events = 0usize;
        let mut retries_seen = Vec::new();
        let out = stream(&r, &mut |_| events += 1, &mut |v| retries_seen.push(v));
        (out, retries_seen, events)
    }

    fn call(base: &str, retries: f64) -> (Result<Value, StreamFail>, Vec<Value>, usize) {
        call_spec(json!({"id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k", "retries": retries}))
    }

    /// A `ureq::Agent` owns the connection pool, so an agent per request means a TCP handshake
    /// (and a TLS one, in the field) per request — the doorway a busy gateway closes on you.
    /// Two requests to one endpoint ride one connection.
    #[test]
    fn two_requests_ride_one_connection() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Answer, Script::Answer]);
        let (a, _, _) = call(&base, 0.0);
        let (b, _, _) = call(&base, 0.0);
        assert!(a.is_ok() && b.is_ok(), "{a:?} {b:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "the second request reused the first socket");
        std::env::remove_var("NO_PROXY");
    }

    /// A body that dies before its first event has shown nothing, so the request is simply sent
    /// again — the documented contract, which a cut body used to break with a flat refusal.
    #[test]
    fn a_body_cut_before_its_first_event_is_retried() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, _) = gateway(vec![Script::Cut, Script::Answer]);
        let (out, retries, _) = call(&base, 3.0);
        let m = out.expect("the second attempt answered");
        assert_eq!(m["content"][0]["text"], "ok");
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert_eq!(retries[0]["reason"], "the connection closed mid-answer");
        std::env::remove_var("NO_PROXY");
    }

    /// A connection that died before answering was never used to send anything the provider
    /// saw: the request goes out again at once, and a user with `retries: 0` still gets an
    /// answer without a retry line for what was not a failure of theirs.
    #[test]
    fn a_request_that_got_no_answer_is_sent_again_at_once() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Close, Script::Answer]);
        let (out, retries, _) = call(&base, 0.0);
        assert!(out.is_ok(), "{out:?}");
        assert!(retries.is_empty(), "no budget spent, nothing said: {retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        std::env::remove_var("NO_PROXY");
    }

    /// One request, one budget: the headers and the body draw on the same count, so the line the
    /// user reads counts 1, 2, 3 — not 1, 2 and then 1, 2 again for the same request.
    #[test]
    fn the_retry_count_spans_the_headers_and_the_body() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, _) = gateway(vec![Script::Close, Script::Close, Script::Cut, Script::Answer]);
        let (out, retries, _) = call(&base, 3.0);
        assert!(out.is_ok(), "{out:?}");
        let attempts: Vec<u64> = retries.iter().map(|r| r["attempt"].as_u64().unwrap()).collect();
        assert_eq!(attempts, vec![1, 2], "the body's retry continues the count: {retries:?}");
        std::env::remove_var("NO_PROXY");
    }

    #[test]
    fn definite_quota_exhaustion_is_not_retried_but_an_ordinary_429_is() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Rate429, Script::Answer]);
        let (out, retries, _) = call_spec(json!({"id":"t/m","api":"openai-completions","baseUrl":base,"apiKey":"k","retries":1,"billing":"quota"}));
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(retries.len(), 1);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);

        let (base, accepted) = gateway(vec![Script::Quota429, Script::Answer]);
        let (out, retries, _) = call_spec(json!({"id":"t/m","api":"openai-completions","baseUrl":base,"apiKey":"k","retries":3,"billing":"quota"}));
        assert!(out.is_err());
        assert!(retries.is_empty(), "{retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        std::env::remove_var("NO_PROXY");
    }

    #[test]
    fn a_streamed_quota_error_is_not_retried() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::QuotaEvent, Script::Answer]);
        let (out, retries, _) = call_spec(json!({"id":"t/m","api":"openai-completions","baseUrl":base,"apiKey":"k","retries":3,"billing":"quota"}));
        assert!(out.is_err());
        assert!(retries.is_empty(), "{retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        std::env::remove_var("NO_PROXY");
    }

    #[test]
    fn a_streamed_ordinary_429_is_retried() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::RateEvent, Script::Answer]);
        let (out, retries, _) = call_spec(json!({"id":"t/m","api":"openai-completions","baseUrl":base,"apiKey":"k","retries":1,"billing":"quota"}));
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(retries.len(), 1);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        std::env::remove_var("NO_PROXY");
    }

    /// The budget is the whole request's: a body that keeps dying cannot spend it twice over.
    #[test]
    fn a_cut_body_cannot_spend_the_budget_twice() {
        let _guard = crate::env_guard();
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let (base, accepted) = gateway(vec![Script::Cut; 20]);
        let (out, retries, _) = call(&base, 2.0);
        assert!(matches!(&out, Err(e) if e.message.contains("gave up after 2 retries")), "{out:?}");
        assert_eq!(retries.len(), 2, "{retries:?}");
        assert_eq!(accepted.load(Ordering::SeqCst), 3, "one attempt plus its two retries");
        std::env::remove_var("NO_PROXY");
    }

    /// A model that takes the request and sends nothing back (the TUI's `connecting · ↓0`): an
    /// interrupt must end the wait for the response headers too, not only a stream under way.
    #[test]
    fn an_interrupt_ends_the_wait_for_a_response_that_never_starts() {
        let _guard = crate::env_guard();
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
        let _guard = crate::env_guard();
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

    fn call_idle(
        base: &str,
        retries: f64,
        idle: Duration,
    ) -> (Result<Value, StreamFail>, Vec<Value>) {
        let spec = json!({"id": "t/m", "api": "openai-completions", "baseUrl": base, "apiKey": "k", "retries": retries});
        let req = json!({"system": "s", "messages": [], "tools": []});
        let abort = Arc::new(AtomicBool::new(false));
        let r = Request { spec: &spec, req: &req, retries: None, abort };
        let mut retries_seen = Vec::new();
        let out = stream_with_idle(&r, &mut |_| {}, &mut |v| retries_seen.push(v), idle);
        (out, retries_seen)
    }

    /// A provider that accepts the request and never sends a response, with no interrupt: the
    /// wall-clock guard ends the wait quickly and the pre-response retry rule still applies —
    /// the first parked attempt is abandoned and the second answers.
    #[test]
    fn a_response_that_never_starts_times_out_and_retries_without_an_interrupt() {
        let _guard = crate::env_guard();
        let saved = std::env::var_os("NO_PROXY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut held: Option<std::net::TcpStream> = None;
            for (n, socket) in listener.incoming().enumerate() {
                let mut s = socket.unwrap();
                if !read_request(&mut s) {
                    continue;
                }
                if n == 0 {
                    held = Some(s);
                    continue;
                }
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.flush();
                break;
            }
            drop(held);
        });
        let t0 = Instant::now();
        let (out, retries) = call_idle(
            &format!("http://{addr}/v1"),
            1.0,
            Duration::from_millis(150),
        );
        let elapsed = t0.elapsed();
        match saved {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        let m = out.expect("the retry after the parked response answered");
        assert_eq!(m["content"][0]["text"], "ok");
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert!(
            retries[0]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("no response after")),
            "the retry names the stall: {retries:?}"
        );
        assert!(elapsed < Duration::from_secs(3), "waited {elapsed:?}");
        server.join().unwrap();
    }

    /// The shape that can defeat a socket read timeout: SSE headers arrive, then only comment
    /// keepalives trickle — bytes keep the socket alive but no model event ever arrives. The
    /// event-based wall clock still calls it stalled instead of waiting for hours.
    #[test]
    fn keepalive_bytes_without_a_model_event_still_time_out() {
        let _guard = crate::env_guard();
        let saved = std::env::var_os("NO_PROXY");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_request(&mut s);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for _ in 0..80 {
                if s.write_all(b": keepalive\n\n").is_err() || s.flush().is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let t0 = Instant::now();
        let (out, retries) =
            call_idle(&format!("http://{addr}/v1"), 0.0, Duration::from_millis(150));
        let elapsed = t0.elapsed();
        match saved {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        let err = out.expect_err("an endless keepalive must not count as progress");
        assert!(
            err.reason.contains("stream stalled") && err.reason.contains("no model event"),
            "{err:?}"
        );
        assert!(retries.is_empty());
        assert!(elapsed < Duration::from_secs(2), "stalled for {elapsed:?}");
        server.join().unwrap();
    }
}
