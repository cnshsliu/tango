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

pub const DEFAULT_RETRIES: u64 = 3;
/// The ceiling on `"retries"` in config, model specs and requests: a longer wait on a failing
/// provider is a slow failure, not resilience. The default is 3; anyone who wants more sets it.
pub const MAX_RETRIES: u64 = 10;
pub const RETRY_BASE_MS: u64 = 1000;
pub const RETRY_MAX_MS: u64 = 15_000;
pub const UNCLASSIFIED_RETRIES: u64 = 3;
pub const STREAM_IDLE_MS: u64 = 180_000;

const RETRY_STATUS: &[u64] = &[408, 409, 425, 429, 500, 502, 503, 504, 529];

/// Resolve the retry count: request > model spec > default, clamped to 0-MAX_RETRIES.
pub fn retry_count(spec: &Value, requested: Option<f64>) -> u64 {
    let n = requested
        .or_else(|| spec.get("retries").and_then(Value::as_f64))
        .unwrap_or(DEFAULT_RETRIES as f64);
    if n.is_finite() {
        (n.floor().max(0.0).min(MAX_RETRIES as f64)) as u64
    } else {
        DEFAULT_RETRIES
    }
}

/// The line shown before a retry, e.g. "⟳ 请求失败（HTTP 503），2 秒后第 1/3 次重试…".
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

/// How a model is paid for, from `spec["billing"]`. `Quota` is a plan with a limited allowance:
/// when that allowance runs out another model may answer, rather than dropping the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillingKind {
    Free,
    Quota,
    Metered,
}

/// The model's billing kind; an absent, null or unknown value is treated as metered.
pub fn billing_kind(spec: &Value) -> BillingKind {
    match spec.get("billing").and_then(Value::as_str) {
        Some("free") => BillingKind::Free,
        Some("quota") => BillingKind::Quota,
        _ => BillingKind::Metered,
    }
}

/// Check `spec["billing"]` for config validation: absent, null or one of free/quota/metered.
pub fn validate_billing(spec: &Value) -> Result<(), String> {
    let v = spec.get("billing");
    match v {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) if matches!(s.as_str(), "free" | "quota" | "metered") => Ok(()),
        Some(other) => Err(format!(
            "billing must be one of free, quota, metered (got {other})"
        )),
    }
}

/// A provider's explicit refusal because an allowance or balance is used up. A plain 429, 401
/// or 503 is not one: those are rate limits, bad keys and outages.
pub fn quota_exhausted(message: &str) -> bool {
    let t = message.to_lowercase();
    let re = regex::Regex::new(
        r"(?i)http\s*402|insufficient[\s_-]*(?:quota|balance|credits?)|(?:quota|credits?|balance)[\s_-]*(?:is\s+)?(?:exhausted|exceeded|depleted|ran\s+out|used\s+up)|balance[\s_-]*insufficient",
    )
    .unwrap();
    if re.is_match(&t) {
        return true;
    }
    // "your usage exceeds this limit" alone is ambiguous: providers also use it for request
    // limits (input tokens, context length, invalid parameters). It counts as exhausted only
    // with an explicit rate-limit / requests-per-day quota context and without those limits.
    if !t.contains("usage exceeds this limit") {
        return false;
    }
    if regex::Regex::new(r"input|token|prompt|context|parameter")
        .unwrap()
        .is_match(&t)
    {
        return false;
    }
    regex::Regex::new(r"rate[\s_-]*limit|requests?\s*(?:per|/)\s*(?:day|week|month)")
        .unwrap()
        .is_match(&t)
}

/// What to do with a model whose own retries are finished, given its billing. A quota model
/// that reports its quota exhausted hands the request to the next model; everything else keeps
/// the classification of `switch_kind`.
pub fn switch_for_model(spec: &Value, message: &str) -> Switch {
    if billing_kind(spec) == BillingKind::Quota && quota_exhausted(message) {
        return Switch::Next;
    }
    switch_kind(message)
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

/// A provider rejection of the prompt's length. A generic HTTP 400 is not one: those stop
/// the turn. This one is recovered by compacting and sending the request again. The
/// patterns name the prompt's length itself, not any 400 that mentions a token count:
/// a quota error ("your usage exceeds this limit") or a validation error naming a
/// parameter is not an overflow.
pub fn context_overflow(message: &str) -> bool {
    let t = message.to_lowercase();
    let over = regex::Regex::new(
        r"maximum context|context.?length|prompt is too long|reduce the length of the input|too many tokens|exceeds this limit.{0,120}(?:input|prompt|token)|(?:input|prompt).{0,80}exceeds this limit",
    )
    .unwrap();
    over.is_match(&t)
}

/// The provider refused because a message carried something other than text (an image).
/// Gateways say this in Chinese or English; a generic HTTP 400 is not one.
pub fn text_only_input(message: &str) -> bool {
    let t = message.to_lowercase();
    let only = regex::Regex::new(
        r"只开放文本|只能有\s*text|只能包含文本|只支持文本|仅支持文本|不支持图片|不支持图像|不支持\s*image|无法处理图片|only (?:accepts?|supports?|allows?) text|text[- ]only|can only (?:contain|have|include) text|only contain text|only have text|messages?.{0,80}only.{0,40}text|image(?:_url| input)? (?:is |are )?not supported|does not support images?|do not support images?|not support images?|unsupported image|vision (?:is )?not supported|expected [`']?text[`']? content",
    )
    .unwrap();
    only.is_match(&t)
}

/// What the user is told when a picture was dropped so they can describe it and go on.
pub fn text_only_notice(zh: bool) -> String {
    if zh {
        "▣ 当前模型只接受文字，图片已从后续请求里摘掉，这一轮没有继续。请用文字描述图片里的内容，再继续输入；若要让模型看图，请 /model 换一个支持图片的模型后重新粘贴。".into()
    } else {
        "▣ This model accepts text only, so the picture was left out of later requests and this turn stopped. Describe the picture in words and continue; to have a model see it, switch with /model to one that accepts images and paste it again.".into()
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retries_default_to_three_and_config_may_raise_them_to_ten() {
        let none = serde_json::json!({});
        // nothing set anywhere: the default is 3, not the old 10
        assert_eq!(retry_count(&none, None), 3);
        // config or the model spec raise it, up to the ceiling of 10
        assert_eq!(retry_count(&none, Some(5.0)), 5);
        assert_eq!(retry_count(&serde_json::json!({"retries": 7.0}), None), 7);
        assert_eq!(retry_count(&none, Some(99.0)), MAX_RETRIES);
        assert_eq!(retry_count(&serde_json::json!({"retries": 99.0}), None), MAX_RETRIES);
        // 0 turns retries off; a request beats the model spec
        assert_eq!(retry_count(&none, Some(0.0)), 0);
        assert_eq!(retry_count(&serde_json::json!({"retries": 8.0}), Some(2.0)), 2);
        // a non-numeric value falls back to the default
        assert_eq!(
            retry_count(&serde_json::json!({"retries": "many"}), None),
            DEFAULT_RETRIES
        );
    }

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

    #[test]
    fn a_context_limit_is_an_overflow_and_a_plain_400_is_not() {
        let reported = "ruaara/qwen4-35b-a3b: HTTP 400 {\"error\":{\"message\":\"This model's maximum context length is 131072 tokens. However, your prompt contains 131623 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt. (parameter=input_tokens, value=131623)\"}}";
        assert!(context_overflow(reported));
        assert!(context_overflow("Prompt is too long"));
        assert!(context_overflow("m/a: HTTP 400 context length exceeded"));
        assert!(!context_overflow("m/a: HTTP 400 invalid request"));
        assert!(!context_overflow("m/a: HTTP 400 unsupported parameter"));
        // a quota or validation 400 that merely mentions a token count is not an overflow:
        // compacting would not help, and the real error would be masked
        assert!(!context_overflow(
            "m/a: HTTP 400 rate limit: your usage exceeds this limit (1000 requests/day)"
        ));
        assert!(!context_overflow("m/a: HTTP 400 unsupported parameter input_tokens"));
    }

    #[test]
    fn a_text_only_refusal_matches_chinese_and_english_and_a_plain_400_does_not() {
        let zh = "ruaara/qwen4-35b-a3b: HTTP 400 {\"error\":{\"message\":\"这个服务只开放文本输入，messages 里只能有 text 内容\",\"type\":\"invalid_request_error\",\"code\":400}}";
        assert!(text_only_input(zh));
        assert!(text_only_input("HTTP 400 only accepts text input"));
        assert!(text_only_input(
            "messages can only contain text content"
        ));
        assert!(text_only_input("image_url is not supported by this model"));
        assert!(text_only_input("This model does not support images"));
        assert!(text_only_input("vision is not supported"));
        assert!(text_only_input("不支持图片输入"));
        assert!(!text_only_input("m/a: HTTP 400 invalid request"));
        assert!(!text_only_input(
            "m/a: HTTP 400 context length exceeded"
        ));
        assert!(!text_only_input("m/a: HTTP 400 unsupported parameter"));
    }

    #[test]
    fn billing_kind_reads_free_quota_metered_and_defaults_to_metered() {
        assert_eq!(billing_kind(&json!({})), BillingKind::Metered);
        assert_eq!(billing_kind(&json!({"billing": null})), BillingKind::Metered);
        assert_eq!(billing_kind(&json!({"billing": "something"})), BillingKind::Metered);
        assert_eq!(billing_kind(&json!({"billing": 3})), BillingKind::Metered);
        assert_eq!(billing_kind(&json!({"billing": "free"})), BillingKind::Free);
        assert_eq!(billing_kind(&json!({"billing": "quota"})), BillingKind::Quota);
        assert_eq!(billing_kind(&json!({"billing": "metered"})), BillingKind::Metered);
    }

    #[test]
    fn validate_billing_accepts_only_none_null_or_the_three_names() {
        assert!(validate_billing(&json!({})).is_ok());
        assert!(validate_billing(&json!({"billing": null})).is_ok());
        for ok in ["free", "quota", "metered"] {
            assert!(validate_billing(&json!({"billing": ok})).is_ok(), "{ok}");
        }
        for bad in [json!({"billing": "paid"}), json!({"billing": ""}), json!({"billing": 1}), json!({"billing": true}), json!({"billing": []}), json!({"billing": {}})] {
            let err = validate_billing(&bad).expect_err(&format!("{bad} must fail"));
            for word in ["free", "quota", "metered"] {
                assert!(err.contains(word), "error {err:?} names {word}");
            }
        }
    }

    #[test]
    fn quota_exhaustion_matches_explicit_exhaustion_only() {
        // explicit exhaustion, including 402 and the variants providers use
        for hit in [
            "m/a: HTTP 402 insufficient balance",
            "m/a: HTTP 429 {\"error\":{\"code\":\"insufficient_quota\",\"message\":\"You exceeded your current quota\"}}",
            "m/a: HTTP 400 rate limit: your usage exceeds this limit (1000 requests/day)",
            "m/a: HTTP 429 rate limit: your usage exceeds this limit (1000 requests/day)",
            "quota exhausted; retry tomorrow",
            "m/a: insufficient-quota",
            "insufficient balance",
            "insufficient_credits",
            "insufficient credit",
            "credit exhausted",
            "balance exceeded",
            "quota depleted",
            "credits ran out",
            "balance used up",
            "balance insufficient",
        ] {
            assert!(quota_exhausted(hit), "{hit} is quota exhaustion");
        }
        // ordinary errors are not quota exhaustion
        for miss in [
            "m/a: HTTP 429 too many requests",
            "m/a: HTTP 401 invalid api key",
            "m/a: HTTP 503 upstream",
            "m/a: HTTP 400 invalid request",
            "m/a: HTTP 400 context length exceeded",
        ] {
            assert!(!quota_exhausted(miss), "{miss} is not quota exhaustion");
        }
        // rate-limit and unrelated errors that mention quota/credit words are not exhaustion,
        // and must not trigger the quota model's dedicated recovery branch
        let quota = json!({"billing": "quota"});
        for miss in [
            "429 Rate limit exceeded. Check your quota.",
            "429 Request quota per minute exceeded.",
            "429 Token rate limit exceeded; credits remaining: 100.",
            "401 Invalid API key. Unable to retrieve balance.",
            "503 Service unavailable. Credit service timeout.",
            "400 Maximum context length exceeded. Reduce token usage.",
            "m/a: HTTP 400 your usage exceeds this limit for input tokens",
            "m/a: HTTP 400 maximum context length exceeded: your usage exceeds this limit",
            "m/a: HTTP 400 invalid parameter: your usage exceeds this limit",
            "m/a: HTTP 429 your usage exceeds this limit",
        ] {
            assert!(!quota_exhausted(miss), "{miss} is not quota exhaustion");
            assert_eq!(
                switch_for_model(&quota, miss),
                switch_kind(miss),
                "{miss} keeps the ordinary switch kind on a quota model"
            );
        }
    }

    #[test]
    fn a_quota_model_moves_to_the_next_model_when_its_quota_is_exhausted() {
        let quota = json!({"billing": "quota"});
        let charged = json!({"billing": "metered"});
        let free = json!({"billing": "free"});
        let exhausted = [
            "m/a: HTTP 402 insufficient balance",
            "m/a: HTTP 429 {\"error\":{\"code\":\"insufficient_quota\"}}",
            "m/a: HTTP 400 rate limit: your usage exceeds this limit",
            "quota exhausted; retry tomorrow",
        ];
        for msg in exhausted {
            assert_eq!(switch_for_model(&quota, msg), Switch::Next, "{msg}");
            // metered and free keep the existing classification (402 is Skip)
            assert_eq!(switch_for_model(&charged, msg), switch_kind(msg), "{msg}");
            assert_eq!(switch_for_model(&free, msg), switch_kind(msg), "{msg}");
        }
        assert_eq!(
            switch_for_model(&charged, "m/a: HTTP 402 insufficient balance"),
            Switch::Skip
        );
        assert_eq!(
            switch_for_model(&free, "m/a: HTTP 402 insufficient balance"),
            Switch::Skip
        );
        // an ordinary 429 on a quota model behaves like before
        let plain_429 = "m/a: HTTP 429 too many requests";
        assert_eq!(switch_for_model(&quota, plain_429), switch_kind(plain_429));
        assert_eq!(switch_for_model(&quota, plain_429), Switch::Next);
        // every non-quota failure on a quota model stays as switch_kind says
        for msg in [
            "m/a: HTTP 401 unauthorized",
            "m/a: unknown model \"m/a\"",
            "m/a: HTTP 503 upstream",
            "m/a: HTTP 400 invalid request",
            "m/a: content policy refusal (内容审查)",
        ] {
            assert_eq!(switch_for_model(&quota, msg), switch_kind(msg), "{msg}");
        }
        // a missing billing field is metered: 402 stays Skip
        assert_eq!(
            switch_for_model(&json!({}), "m/a: HTTP 402 insufficient balance"),
            Switch::Skip
        );
    }
}
