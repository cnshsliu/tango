//! Cost in USD from a model's price table (long-input tiers, cache read/write). Mirrors registry.costUsd.
use serde_json::Value;

pub fn cost_usd(spec: &Value, u: &Value) -> f64 {
    let Some(cost) = spec.get("cost") else {
        return 0.0;
    };
    if cost.is_null() {
        return 0.0;
    }
    let mut p = cost.clone();
    if let Some(tiers) = cost["tiers"].as_array() {
        let input = u["input"].as_u64().unwrap_or(0);
        for t in tiers {
            if input > t["above"].as_u64().unwrap_or(0) {
                p = t.clone();
            }
        }
    }
    let num = |v: &Value, k: &str| v[k].as_f64().unwrap_or(0.0);
    let input = u["input"].as_u64().unwrap_or(0) as f64;
    let output = u["output"].as_u64().unwrap_or(0) as f64;
    let read = u["cacheRead"].as_u64().unwrap_or(0) as f64;
    let write = u["cacheWrite"].as_u64().unwrap_or(0) as f64;
    let fresh = (input - read - write).max(0.0);
    let pin = num(&p, "input");
    (fresh * pin
        + read * p["cacheRead"].as_f64().unwrap_or(pin)
        + write * p["cacheWrite"].as_f64().unwrap_or(pin)
        + output * num(&p, "output"))
        / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn tiers_and_cache() {
        let spec = json!({"cost":{"input":1.0,"output":2.0,"cacheRead":0.1,"tiers":[{"above":1000,"input":3.0,"output":6.0}]}});
        let u = json!({"input":500,"output":100});
        assert!((cost_usd(&spec, &u) - (500.0 + 200.0) / 1e6).abs() < 1e-12);
        let u2 = json!({"input":2000,"output":100,"cacheRead":500});
        assert!((cost_usd(&spec, &u2) - (1500.0 * 3.0 + 500.0 * 3.0 + 600.0) / 1e6).abs() < 1e-12);
        assert_eq!(cost_usd(&json!({}), &u), 0.0);
    }
}
