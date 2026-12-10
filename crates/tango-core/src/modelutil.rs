//! models/util.ts pure parts: key env naming, retry count/text, SSE payload parse, content-policy
//! refusal detection and stream-error classification. The transport/retry loops land with the
//! M5 HTTP wiring; these are the byte-exact decision functions parity pins today.
use serde_json::Value;

/// An apiKey written in UPPER_SNAKE names an environment variable.
pub fn key_env_name(spec: &Value) -> Option<String> {
    let k = spec.get("apiKey").and_then(Value::as_str)?;
    if regex::Regex::new(r"^[A-Z_][A-Z0-9_]*$")
        .unwrap()
        .is_match(k)
    {
        Some(k.to_string())
    } else {
        None
    }
}

pub const DEFAULT_RETRIES: u64 = 10;
pub const RETRY_BASE_MS: u64 = 1000;
pub const RETRY_MAX_MS: u64 = 15_000;
pub const UNCLASSIFIED_RETRIES: u64 = 3;
pub const STREAM_IDLE_MS: u64 = 180_000;

const RETRY_STATUS: &[u64] = &[408, 409, 425, 429, 500, 502, 503, 504, 529];

/// Resolve the retry count: request > model spec > default, clamped to 0-10.
pub fn retry_count(spec: &Value, requested: Option<f64>) -> u64 {
    let n = requested
        .or_else(|| spec.get("retries").and_then(Value::as_f64))
        .unwrap_or(DEFAULT_RETRIES as f64);
    if n.is_finite() {
        (n.floor().max(0.0).min(10.0)) as u64
    } else {
        DEFAULT_RETRIES
    }
}

/// The line shown before a retry, e.g. "⟳ 请求失败（HTTP 503），2 秒后第 1/10 次重试…".
pub fn retry_text(attempt: u64, max: u64, reason: &str, delay_ms: f64) -> String {
    let secs = (delay_ms / 1000.0).round().max(1.0) as u64;
    format!("⟳ 请求失败（{reason}），{secs} 秒后第 {attempt}/{max} 次重试…")
}

/// JSON.parse an SSE payload, with a readable error when a gateway sends something else.
pub fn parse_event(spec_id: &str, data: &str) -> Result<Value, String> {
    serde_json::from_str(data).map_err(|_| {
        format!(
            "{spec_id}: malformed stream event: {}",
            data.chars().take(200).collect::<String>()
        )
    })
}

const CONTENT_BLOCK: &str = r#"(?i)data_inspection_failed|content_filter|content\s?policy|content\s?exists\s?risk|"code"\s*:\s*"?1301"?|errcode"?.{0,4}1301|sensitive_words|不安全或敏感|敏感词|内容审查|请求被拒绝|request\s+.{0,30}declined|high.?risk"#;

/// The human-readable reason when text is a content-policy refusal, else None.
pub fn content_block_detail(text: &str) -> Option<String> {
    let re = regex::Regex::new(CONTENT_BLOCK).unwrap();
    let hit = re.find(text)?;
    if let Ok(e) = serde_json::from_str::<Value>(text) {
        let err = e.get("error").unwrap_or(&e);
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
        let code = err.get("code").or_else(|| err.get("err_code"));
        if !msg.is_empty() || code.is_some() {
            let mut parts: Vec<String> = Vec::new();
            if let Some(c) = code {
                parts.push(match c {
                    Value::String(s) => s.clone(),
                    Value::Null => "null".to_string(),
                    other => other.to_string(),
                });
            }
            if !msg.is_empty() {
                parts.push(msg.to_string());
            }
            let joined = parts.join(" · ");
            if !joined.is_empty() {
                return Some(joined.chars().take(160).collect());
            }
        }
    }
    Some(hit.as_str().chars().take(80).collect())
}

const PERMANENT_ERROR: &str = r"(?i)invalid.?request|invalid.?prompt|authenticat|unauthori[sz]ed|permission|forbidden|not.?found|unknown model|no such model|does not exist|billing|insufficient|balance|quota|credit|unsupported|context.?length|too (long|large)|max.?tokens|content.?(filter|policy)|safety|moderation|risk|deprecat";
const TRANSIENT_ERROR: &str = r"(?i)overload|rate.?limit|too many requests|timeout|timed out|temporar|unavailab|upstream|internal|server.?error|gateway|try again|transient|went wrong";

/// Classify a stream `error` object: numeric status first, then words; unknown → "maybe".
pub fn api_error_retry(err: &Value) -> &'static str {
    let e = if err.is_object() { err } else { &Value::Null };
    let raw_code = e
        .get("status")
        .filter(|v| !v.is_null())
        .or_else(|| e.get("http_status").filter(|v| !v.is_null()))
        .or_else(|| {
            let c = e.get("code")?;
            match c {
                Value::Number(_) => Some(c),
                Value::String(s) if regex::Regex::new(r"^\d{3}$").unwrap().is_match(s) => Some(c),
                _ => None,
            }
        });
    if let Some(c) = raw_code {
        let n = match c {
            Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
            Value::String(s) => s.parse::<f64>().unwrap_or(f64::NAN),
            _ => f64::NAN,
        };
        if n.is_finite() {
            return if RETRY_STATUS.contains(&(n as u64)) {
                "yes"
            } else {
                "no"
            };
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for k in ["type", "code", "message"] {
        if let Some(v) = e.get(k) {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if !s.is_empty() {
                parts.push(s);
            }
        }
    }
    if let Value::String(s) = err {
        if !s.is_empty() {
            parts.push(s.clone());
        }
    }
    let text = parts.join(" ");
    if regex::Regex::new(PERMANENT_ERROR).unwrap().is_match(&text) {
        return "no";
    }
    if regex::Regex::new(TRANSIENT_ERROR).unwrap().is_match(&text) {
        return "yes";
    }
    "maybe"
}

/// (message, retry class, reason) for a stream `error` event; BlockedError detail when refusal.
pub fn stream_api_error(
    spec_id: &str,
    err: &Value,
) -> (String, &'static str, String, Option<String>) {
    let raw = match err {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap(),
    };
    let quoted = serde_json::to_string(err).unwrap();
    if let Some(blocked) = content_block_detail(&raw) {
        return (
            format!("{spec_id}: content policy refusal ({blocked})"),
            "no",
            String::new(),
            Some(blocked),
        );
    }
    let e = if err.is_object() { err } else { &Value::Null };
    let type_ = ["type", "code"]
        .iter()
        .find_map(|k| e.get(k).and_then(Value::as_str))
        .unwrap_or("error");
    let message = match e.get("message").and_then(Value::as_str) {
        Some(m) => m.to_string(),
        None => match err {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap(),
        },
    };
    let reason = format!("{type_}: {message}").chars().take(120).collect();
    (
        format!("{spec_id}: {quoted}"),
        api_error_retry(err),
        reason,
        None,
    )
}

/// Network cause hints (Node error codes) instead of a bare "fetch failed".
pub fn describe_net_error(message: &str, code: Option<&str>) -> String {
    let hints: &[(&str, &str)] = &[
        (
            "ENOTFOUND",
            "DNS lookup failed (offline, or a proxy is needed: set https_proxy)",
        ),
        ("EAI_AGAIN", "DNS lookup timed out"),
        ("ECONNREFUSED", "connection refused"),
        ("ECONNRESET", "connection reset"),
        ("ETIMEDOUT", "connection timed out"),
        ("UND_ERR_CONNECT_TIMEOUT", "connection timed out"),
        ("CERT_HAS_EXPIRED", "TLS certificate expired"),
        (
            "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
            "TLS certificate not trusted",
        ),
    ];
    if let Some(c) = code {
        if let Some((_, h)) = hints.iter().find(|(k, _)| *k == c) {
            return format!("{h} [{c}]");
        }
    }
    let mut parts = vec![message.to_string()];
    if let Some(c) = code {
        parts.push(format!("[{c}]"));
    }
    parts.join(" ")
}

/// Retry-After in ms (seconds or an HTTP date), capped at 60s; None when absent or bad.
pub fn retry_after_ms(header: Option<&str>, now_ms: i64) -> Option<u64> {
    let h = header?;
    let ms = match h.parse::<f64>() {
        Ok(secs) if secs.is_finite() => secs * 1000.0,
        _ => (http_date_ms(h)? - now_ms) as f64,
    };
    if ms.is_finite() && ms >= 0.0 {
        Some((ms.min(60_000.0)) as u64)
    } else {
        None
    }
}

fn http_date_ms(s: &str) -> Option<i64> {
    // IMF-fixdate: Sun, 06 Nov 1994 08:49:37 GMT
    let re = regex::Regex::new(
        r"^[A-Za-z]{3}, (\d{2}) ([A-Za-z]{3}) (\d{4}) (\d{2}):(\d{2}):(\d{2}) GMT$",
    )
    .unwrap();
    let c = re.captures(s)?;
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = months.iter().position(|x| *x == &c[2])? as i64 + 1;
    let d: i64 = c[1].parse().ok()?;
    let y: i64 = c[3].parse().ok()?;
    let (hh, mm, ss): (i64, i64, i64) =
        (c[4].parse().ok()?, c[5].parse().ok()?, c[6].parse().ok()?);
    let days = crate::liveness::days_from_civil_pub(y, m, d);
    Some((days * 86400 + hh * 3600 + mm * 60 + ss) * 1000)
}

/// What to do with a model once its own retries are finished.
/// `Skip`: this process does not try it again (the account or the id is dead).
/// `Next`: another model may answer this request; the next prompt starts at the front again.
/// `Stop`: the request itself will fail everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Stop,
    Next,
    Skip,
}

/// Balance, a rejected key, and a missing model are `Skip`. A content refusal is `Next`.
/// An invalid request or a context that does not fit is `Stop`. Anything else (network,
/// 429, 5xx, an unclassified error) is `Next`.
pub fn switch_kind(message: &str) -> Switch {
    if content_block_detail(message).is_some() {
        return Switch::Next;
    }
    let t = message.to_lowercase();
    let skip = regex::Regex::new(
        r"billing|insufficient|balance|quota|\bcredits?\b|payment|http 402|unauthori[sz]ed|authentication|forbidden|http 401|http 403|invalid api key|invalid key|unknown model|no such model|does not exist|model not found|http 404|deprecat",
    )
    .unwrap();
    if skip.is_match(&t) {
        return Switch::Skip;
    }
    let stop = regex::Regex::new(
        r"invalid.?request|invalid.?prompt|context.?length|too long|too large|maximum context|max tokens|http 400|unsupported",
    )
    .unwrap();
    if stop.is_match(&t) {
        return Switch::Stop;
    }
    Switch::Next
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    #[test]
    fn failures_sort_into_stop_next_and_skip() {
        assert_eq!(switch_kind("m/a: HTTP 402 insufficient balance"), Switch::Skip);
        assert_eq!(switch_kind("m/a: HTTP 401 unauthorized"), Switch::Skip);
        assert_eq!(switch_kind("m/a: unknown model \"m/a\""), Switch::Skip);
        assert_eq!(
            switch_kind("m/a: content policy refusal (内容审查)"),
            Switch::Next
        );
        assert_eq!(
            switch_kind("m/a: cannot reach api.example: timed out (gave up after 10 retries)"),
            Switch::Next
        );
        assert_eq!(switch_kind("m/a: HTTP 503 upstream"), Switch::Next);
        assert_eq!(switch_kind("m/a: HTTP 400 invalid request"), Switch::Stop);
        assert_eq!(
            switch_kind("m/a: HTTP 400 context length exceeded"),
            Switch::Stop
        );
    }
}
