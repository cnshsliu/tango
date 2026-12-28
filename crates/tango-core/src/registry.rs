//! models/registry.ts pure parts: platform naming, free-model detection, display grouping and
//! api-kind validation. The builtin model table lives in shared/builtin-models.json (M0) and is read
//! by config::load_models; costUsd is cost.rs.
use serde_json::Value;

pub fn adapter_for(spec: &Value) -> Result<&'static str, String> {
    match spec.get("api").and_then(Value::as_str).unwrap_or("") {
        "anthropic-messages" => Ok("anthropic"),
        "openai-completions" => Ok("openai"),
        other => Err(format!("unknown api kind: {other}")),
    }
}

pub fn platform_of(m: &Value) -> Option<String> {
    m.get("platform")
        .and_then(Value::as_str)
        .or_else(|| m.get("provider").and_then(Value::as_str))
        .map(|s| s.to_string())
}

/// A model with zero marginal cost. Explicit free/quota plans need no rate table; a metered
/// zero-price table also qualifies, while an unpriced metered model is not free.
pub fn is_free_model(m: &Value) -> bool {
    if crate::modelutil::billing_kind(m) != crate::modelutil::BillingKind::Metered {
        return true;
    }
    match m.get("cost") {
        Some(c) if c.is_object() => {
            c.get("input").and_then(Value::as_f64) == Some(0.0)
                && c.get("output").and_then(Value::as_f64) == Some(0.0)
        }
        _ => false,
    }
}

pub fn display_platform(m: &Value) -> Option<String> {
    if let Some(p) = m.get("platform").and_then(Value::as_str) {
        return Some(p.to_string());
    }
    if is_free_model(m) {
        Some("free".to_string())
    } else {
        m.get("provider")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
    }
}

/// Group for display: virtual "free" first, then source platforms in first-appearance order.
pub fn group_models(models: &[Value]) -> Vec<(Option<String>, Vec<Value>)> {
    let mut order: Vec<Option<String>> = Vec::new();
    let mut groups: std::collections::BTreeMap<Option<String>, Vec<Value>> = Default::default();
    for m in models {
        let p = display_platform(m);
        if !groups.contains_key(&p) {
            order.push(p.clone());
        }
        groups.entry(p).or_default().push(m.clone());
    }
    let mut out: Vec<(Option<String>, Vec<Value>)> = Vec::new();
    if let Some(free) = groups.get(&Some("free".to_string())) {
        if !free.is_empty() {
            out.push((Some("free".to_string()), free.clone()));
        }
    }
    for p in order {
        if p.as_deref() != Some("free") {
            out.push((p.clone(), groups[&p].clone()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn grouping() {
        let ms = json!([
            {"provider":"a","cost":{"input":0,"output":0}},
            {"provider":"a","billing":"free"},
            {"provider":"a","billing":"quota"},
            {"provider":"b","platform":"B","cost":{"input":1,"output":1}},
            {"provider":"a","cost":{"input":1,"output":1}},
            {"provider":"c"}
        ]);
        let g = group_models(ms.as_array().unwrap());
        assert_eq!(
            g.iter()
                .map(|(p, _)| p.as_deref().unwrap_or(""))
                .collect::<Vec<_>>(),
            vec!["free", "B", "a", "c"]
        );
        assert_eq!(g[0].1.len(), 3);
    }
    #[test]
    fn free_needs_both_zero() {
        assert!(is_free_model(&json!({"cost":{"input":0,"output":0}})));
        assert!(!is_free_model(&json!({"cost":{"input":0,"output":1}})));
        assert!(!is_free_model(&json!({})));
        assert!(is_free_model(&json!({"billing":"free"})));
        assert!(is_free_model(&json!({"billing":"quota","cost":{"input":1,"output":1}})));
        assert!(!is_free_model(&json!({"billing":"metered","cost":{"input":0,"output":1}})));
        assert!(!is_free_model(&json!({"billing":"freee"})));
    }
    #[test]
    fn api_kinds() {
        assert!(adapter_for(&json!({"api":"anthropic-messages"})).is_ok());
        assert!(adapter_for(&json!({"api":"openai-completions"})).is_ok());
        assert_eq!(
            adapter_for(&json!({"api":"x"})).unwrap_err(),
            "unknown api kind: x"
        );
    }
}
