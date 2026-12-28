//! Cost in USD from a model's price table (long-input tiers, cache read/write). Mirrors registry.costUsd.
//!
//! Two things live here besides the arithmetic, both about *not lying to the user*:
//!
//! - [`priced`] tells "this model has no price table" (unknown cost) from "this model is priced at
//!   zero" (a subscription plan, whose marginal cost really is 0). The old code returned `0.0` for
//!   both, so an unpriced model showed `$0.00` — indistinguishable from a free one, and the user
//!   could not tell that cost was simply invisible.
//! - [`cny`] / [`usd_to_cny`] render the same number in CNY, the unit the bills are actually paid
//!   in. The rate is `cnyRate` from `config.json` (default [`DEFAULT_CNY_RATE`]).
//!
//! The accounting unit and formula stay exactly as they were (`cost_usd`, f64 USD per the table):
//! CNY is a *display* conversion, so `costUsd` in the frames and the session log keeps its meaning.
use serde_json::Value;

/// USD→CNY when `config.json` says nothing. The user's own reference rate (2026-11: 6.66).
pub const DEFAULT_CNY_RATE: f64 = 6.66;

/// Whether a model's price is *known*. `Some` rates means known — including all-zero, which is a
/// priced-at-zero plan. Explicit free/quota models are also known to have zero marginal cost with
/// or without a table. For a metered model, a missing or null `cost` means the cost is unknown,
/// and the UI must say 「未定价」/ "unpriced" rather than show a confident `0.00`.
pub fn priced(spec: &Value) -> bool {
    if crate::modelutil::billing_kind(spec) != crate::modelutil::BillingKind::Metered {
        // Free and quota plans have a known zero marginal cost even without a rate table.
        return true;
    }
    spec.get("cost").is_some_and(|c| !c.is_null())
}

/// The exchange rate to display CNY with: `cnyRate` from `config.json` when it is a positive
/// number, else [`DEFAULT_CNY_RATE`]. A rate of 0 (or a non-number) would divide by zero or
/// silently zero every amount, so both fall back.
pub fn cny_rate() -> f64 {
    let cfg = crate::config::load_config();
    match cfg.get("cnyRate").and_then(|v| v.as_f64()) {
        Some(r) if r > 0.0 => r,
        _ => DEFAULT_CNY_RATE,
    }
}

/// The same rate, from a config value already in hand (the serve reads config once per frame).
pub fn cny_rate_from(cfg: &Value) -> f64 {
    match cfg.get("cnyRate").and_then(|v| v.as_f64()) {
        Some(r) if r > 0.0 => r,
        _ => DEFAULT_CNY_RATE,
    }
}

pub fn usd_to_cny(usd: f64, rate: f64) -> f64 {
    usd * rate
}

/// `¥12.34` — the shape every CNY amount in the UI uses (two decimals, `¥` prefix, no thousands
/// separator so it stays narrow in a status bar).
pub fn cny(amount: f64) -> String {
    format!("¥{amount:.2}")
}

/// `$0.0123` — USD keeps more precision because it is the accounting unit: a single small call is
/// fractions of a cent, and rounding it to 2 decimals would read as `$0.00`.
pub fn usd(amount: f64) -> String {
    format!("${amount:.4}")
}

/// The full money label for a cost that may be unknown: `¥8.22 ($1.23)` for a priced model,
/// 「未定价」/ "unpriced" when there is no table. `zh` picks the wording.
pub fn label(usd_amount: f64, rate: f64, known: bool, zh: bool) -> String {
    if !known {
        return if zh { "未定价".into() } else { "unpriced".into() };
    }
    format!("{} ({})", cny(usd_to_cny(usd_amount, rate)), usd(usd_amount))
}

/// Cost for one usage record. Explicit free/quota plans ignore any stale rate table and always
/// return zero; metered models use their table, tiers and cache rates.
pub fn cost_usd(spec: &Value, u: &Value) -> f64 {
    if crate::modelutil::billing_kind(spec) != crate::modelutil::BillingKind::Metered {
        return 0.0;
    }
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

/// What one request would cost, before sending it: the session's current context as the input,
/// an estimated output. Used by the pre-send warning (P0-2) and the budget gate (P0-1) — it reads
/// only information already in hand, so it costs nothing.
pub fn estimate(spec: &Value, context_tokens: u64, expected_output: u64) -> f64 {
    cost_usd(
        spec,
        &serde_json::json!({
            "input": context_tokens,
            "output": expected_output,
            "cacheRead": 0,
            "cacheWrite": 0,
        }),
    )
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

    #[test]
    fn unpriced_is_not_the_same_as_free() {
        // no table at all: cost is unknown, and the UI must say so
        assert!(!priced(&json!({"id": "m/a"})));
        assert!(!priced(&json!({"id": "m/a", "cost": null})));
        // a plan priced at zero: known to be free
        assert!(priced(&json!({"id": "m/b", "cost": {"input": 0, "output": 0}})));
        assert_eq!(
            cost_usd(&json!({"cost": {"input": 0, "output": 0}}), &json!({"input": 9_000_000})),
            0.0
        );
        // and a normal table is priced
        assert!(priced(&json!({"cost": {"input": 1.0}})));
    }

    #[test]
    fn free_and_quota_are_priced_zero_even_with_a_stale_price_table() {
        for kind in ["free", "quota"] {
            let bare = json!({"billing":kind});
            let stale = json!({"billing":kind,"cost":{"input":100.0,"output":500.0}});
            assert!(priced(&bare), "{kind}");
            assert!(priced(&stale), "{kind}");
            assert_eq!(cost_usd(&bare, &json!({"input":9000,"output":1000,"cacheRead":9000,"cacheWrite":9000})), 0.0);
            assert_eq!(cost_usd(&stale, &json!({"input":9000,"output":1000,"cacheRead":9000,"cacheWrite":9000})), 0.0);
            assert_eq!(estimate(&bare, 600_000, 8_192), 0.0);
            assert_eq!(estimate(&stale, 600_000, 8_192), 0.0);
        }
        assert!(!priced(&json!({"billing":"metered"})));
        assert!(!priced(&json!({"billing":"freee"})));
        let unknown = json!({"billing":"freee","cost":{"input":100.0}});
        assert!(priced(&unknown));
        assert!(cost_usd(&unknown, &json!({"input":1_000_000})) > 0.0);
    }

    #[test]
    fn money_labels() {
        assert_eq!(cny(12.3456), "¥12.35");
        assert_eq!(usd(0.0012345), "$0.0012");
        // the default rate turns $1.00 into ¥6.66
        assert_eq!(label(1.0, DEFAULT_CNY_RATE, true, true), "¥6.66 ($1.0000)");
        assert_eq!(label(0.0, DEFAULT_CNY_RATE, false, true), "未定价");
        assert_eq!(label(0.0, DEFAULT_CNY_RATE, false, false), "unpriced");
    }

    #[test]
    fn a_bad_rate_falls_back() {
        // a rate of 0 would zero every amount; a negative one would invert it
        assert_eq!(cny_rate_from(&json!({"cnyRate": 0})), DEFAULT_CNY_RATE);
        assert_eq!(cny_rate_from(&json!({"cnyRate": -1})), DEFAULT_CNY_RATE);
        assert_eq!(cny_rate_from(&json!({"cnyRate": "6.66"})), DEFAULT_CNY_RATE);
        assert_eq!(cny_rate_from(&json!({"cnyRate": 7.2})), 7.2);
        assert_eq!(cny_rate_from(&json!({})), DEFAULT_CNY_RATE);
    }

    /// The cost model checked against REAL billed rows.
    ///
    /// These ten rows are taken from the upstream account's own export (35,761 billed requests,
    /// 2026-12-14) for `claude-opus-5-5` on the `tkhub-claude-max-001` key, with its 2.5× billing
    /// multiplier. Solving the four rates from that account's data gives the catalogue
    /// ¥4 input / ¥20 output / ¥0.20 cache read / ¥5 cache write per million, which the multiplier
    /// turns into the ¥10 / ¥50 / ¥0.50 / ¥12.50 the incident report quotes — and those rates
    /// reproduce all 1,217 rows on that key to the cent.
    ///
    /// The point of keeping them here: the numbers in this file are the invoice. If the formula,
    /// the cache handling or the unit ever drifts, this test fails with a row that no longer
    /// matches what the provider actually charged.
    #[test]
    fn the_formula_reproduces_real_billed_rows() {
        // (input_total, output, cacheRead, cacheWrite, the CNY the provider charged)
        let rows: [(u64, u64, u64, u64, f64); 10] = [
            (18, 4, 0, 0, 0.0003800000),
            (460546, 320, 0, 20046, 4.6715750000),
            (23798, 3, 22741, 67, 0.0222580000),
            (71220, 1286, 25832, 0, 0.5310960000),
            (23845, 3, 22741, 133, 0.0228930000),
            (302433, 2560, 27208, 157, 2.8942465000),
            (203900, 2482, 23312, 0, 1.9416360000),
            (442, 6, 0, 0, 0.0047200000),
            (270647, 1200, 37820, 4, 2.4071900000),
            (161293, 66, 28767, 0, 1.3429435000),
        ];
        let rate = 6.66;
        let mult = 2.5; // the key's billing multiplier, already applied in the charged amount
        let spec = json!({"cost": {
            "input": 4.0 / rate, "output": 20.0 / rate,
            "cacheRead": 0.2 / rate, "cacheWrite": 5.0 / rate,
        }});
        for (input, output, cache_read, cache_write, charged) in rows {
            let u = json!({"input": input, "output": output,
                           "cacheRead": cache_read, "cacheWrite": cache_write});
            let ours = usd_to_cny(cost_usd(&spec, &u), rate) * mult;
            let err = (ours - charged).abs() / charged;
            assert!(
                err < 0.01,
                "row {input}/{output}/{cache_read}/{cache_write}: ours ¥{ours:.6} vs charged ¥{charged:.6} ({:.2}%)",
                err * 100.0
            );
        }
    }

    #[test]
    fn the_estimate_prices_the_context_about_to_be_sent() {
        let spec = json!({"cost": {"input": 10.0, "output": 50.0}});
        // 600K of context at $10/M is $6, plus 8K of output at $50/M is $0.40
        let e = estimate(&spec, 600_000, 8_192);
        assert!((e - (6.0 + 0.4096)).abs() < 1e-9, "{e}");
        // an unpriced model estimates 0 — callers must consult `priced` before trusting it
        assert_eq!(estimate(&json!({"id": "x"}), 600_000, 8_192), 0.0);
    }
}
