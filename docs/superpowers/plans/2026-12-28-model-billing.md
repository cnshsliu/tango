# Model Billing Kinds Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `billing: "free" | "quota" | "metered"` to model specs, with zero marginal cost for free/quota and next-prompt recovery after explicit quota exhaustion.

**Architecture:** Keep models as `serde_json::Value`. Add pure billing/error classifiers in `modelutil`, preserve `billing` as the sole user-policy overlay on live gateway rows, and reuse the existing `Switch::Next` failover lifetime rather than adding round state. Cost and transport read the same classifier so all call sites agree.

**Tech Stack:** Rust, `serde_json`, `regex`, `ureq`, Cargo tests, Markdown docs.

**Spec:** `docs/superpowers/specs/2026-12-28-model-billing-design.md`

**Completion:** All seven tasks were implemented and verified on 2026-12-28. The checkbox list below is the original execution plan.

**Execution worktree:** `/Users/lucas/.tango/worktrees/model-billing`, branch `tango/model-billing`. Do not stage or commit unrelated changes in `/Users/lucas/tango`.

---

### Task 1: Billing and error classifiers

**Files:**
- Modify: `crates/tango-core/src/modelutil.rs`

- [ ] **Step 1: Write failing classifier tests**

Append to `modelutil.rs`'s `switch_tests` module:

```rust
use serde_json::json;

#[test]
fn billing_defaults_to_metered_and_validates_the_three_kinds() {
    assert_eq!(billing_kind(&json!({})), BillingKind::Metered);
    assert_eq!(billing_kind(&json!({"billing":"free"})), BillingKind::Free);
    assert_eq!(billing_kind(&json!({"billing":"quota"})), BillingKind::Quota);
    assert_eq!(billing_kind(&json!({"billing":"metered"})), BillingKind::Metered);
    assert!(validate_billing(&json!({"billing":"free"})).is_ok());
    assert!(validate_billing(&json!({})).is_ok());
    let err = validate_billing(&json!({"billing":"unlimited"})).unwrap_err();
    assert!(err.contains("free") && err.contains("quota") && err.contains("metered"));
}

#[test]
fn only_quota_models_recover_from_explicit_exhaustion_with_next() {
    let quota = json!({"billing":"quota"});
    let metered = json!({"billing":"metered"});
    for message in [
        "m/a: HTTP 402 insufficient balance",
        "m/a: HTTP 429 {\"error\":{\"code\":\"insufficient_quota\"}}",
        "m/a: HTTP 400 rate limit: your usage exceeds this limit (1000 requests/day)",
        "m/a: quota exhausted; retry tomorrow",
    ] {
        assert!(quota_exhausted(message), "{message}");
        assert_eq!(switch_for_model(&quota, message), Switch::Next, "{message}");
    }
    assert!(!quota_exhausted("m/a: HTTP 429 too many requests"));
    assert!(!quota_exhausted("m/a: HTTP 401 invalid api key"));
    assert!(!quota_exhausted("m/a: HTTP 503 upstream"));
    assert_eq!(switch_for_model(&quota, "HTTP 429 too many requests"), switch_kind("HTTP 429 too many requests"));
    assert_eq!(switch_for_model(&metered, "HTTP 402 insufficient balance"), Switch::Skip);
    assert_eq!(switch_for_model(&json!({"billing":"free"}), "HTTP 402 insufficient balance"), Switch::Skip);
}
```

- [ ] **Step 2: Verify RED**

Run: `cargo test -p tango-core modelutil::switch_tests`

Expected: compilation fails because `BillingKind`, `billing_kind`, `validate_billing`, `quota_exhausted`, and `switch_for_model` do not exist.

- [ ] **Step 3: Implement the classifiers**

Add before the existing `Switch` enum in `modelutil.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillingKind {
    Free,
    Quota,
    Metered,
}

pub fn billing_kind(spec: &Value) -> BillingKind {
    match spec.get("billing").and_then(Value::as_str) {
        Some("free") => BillingKind::Free,
        Some("quota") => BillingKind::Quota,
        _ => BillingKind::Metered,
    }
}

pub fn validate_billing(spec: &Value) -> Result<(), String> {
    match spec.get("billing") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) if matches!(s.as_str(), "free" | "quota" | "metered") => Ok(()),
        _ => Err("billing must be one of \"free\", \"quota\", \"metered\"".into()),
    }
}

/// Explicit plan exhaustion, not a transient rate limit or a dead credential/model id.
pub fn quota_exhausted(message: &str) -> bool {
    let t = message.to_lowercase();
    regex::Regex::new(
        r"insufficient[_ -]?(?:quota|balance|credits?)|(?:quota|credits?|balance).{0,50}(?:exhausted|exceeded|depleted|ran out|used up)|balance.{0,20}insufficient|http\s+402|usage exceeds this limit",
    )
    .unwrap()
    .is_match(&t)
}
```

Add after `switch_kind`:

```rust
pub fn switch_for_model(spec: &Value, message: &str) -> Switch {
    if billing_kind(spec) == BillingKind::Quota && quota_exhausted(message) {
        Switch::Next
    } else {
        switch_kind(message)
    }
}
```

- [ ] **Step 4: Verify GREEN and existing classification tests**

Run: `cargo test -p tango-core modelutil::switch_tests`

Expected: all `modelutil::switch_tests` pass; the existing metered classification expectations remain unchanged.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/modelutil.rs
git commit -m "feat(core): classify model billing and quota exhaustion"
```

### Task 2: Validate models.json and preserve billing across live catalogs

**Files:**
- Modify: `crates/tango-core/src/config.rs:181-238,289-359,690-840`

- [ ] **Step 1: Write failing load and overlay tests**

Add to `config.rs`'s test module:

```rust
#[test]
fn models_json_billing_is_loaded_and_invalid_values_are_named() {
    let _guard = crate::env_guard();
    let dir = std::env::temp_dir().join(format!("tango-billing-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let prev = std::env::var_os("TANGO_HOME");
    std::env::set_var("TANGO_HOME", &dir);
    let rows = json!([
        {"id":"test/free","billing":"free"},
        {"id":"test/quota","billing":"quota"},
        {"id":"test/paid","billing":"metered"},
        {"id":"test/default"}
    ]);
    std::fs::write(dir.join("models.json"), rows.to_string()).unwrap();
    let loaded = try_load_models().unwrap();
    let kind = |id: &str| crate::modelutil::billing_kind(loaded.iter().find(|m| m["id"] == id).unwrap());
    assert_eq!(kind("test/free"), crate::modelutil::BillingKind::Free);
    assert_eq!(kind("test/quota"), crate::modelutil::BillingKind::Quota);
    assert_eq!(kind("test/paid"), crate::modelutil::BillingKind::Metered);
    assert_eq!(kind("test/default"), crate::modelutil::BillingKind::Metered);
    std::fs::write(dir.join("models.json"), json!([{"id":"test/bad","billing":"unlimited"}]).to_string()).unwrap();
    let err = try_load_models().unwrap_err();
    assert!(err.contains("test/bad") && err.contains("billing") && err.contains("models.json"), "{err}");
    match prev {
        Some(v) => std::env::set_var("TANGO_HOME", v),
        None => std::env::remove_var("TANGO_HOME"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
```

In `a_fetched_gateway_row_replaces_a_models_json_row_whole`, add `"billing":"quota"` to `base[0]` and append:

```rust
assert_eq!(row["billing"], "quota", "the user's billing policy alone survives live replacement");
```

- [ ] **Step 2: Verify RED**

Run each independently:

```sh
cargo test -p tango-core config::tests::models_json_billing_is_loaded_and_invalid_values_are_named
cargo test -p tango-core config::tests::a_fetched_gateway_row_replaces_a_models_json_row_whole
```

Expected: the first reports that the invalid value loaded without error; the second reports that the fetched row lacks `billing == "quota"`.

- [ ] **Step 3: Implement validation and the billing-only overlay**

Inside `try_load_models`'s loop over `user`, before API-key validation:

```rust
if let Err(e) = crate::modelutil::validate_billing(m) {
    return Err(format!("{}: model {id}: {e}", path.to_string_lossy()));
}
```

At the start of `fold_live_catalog`, after the empty-catalog early return:

```rust
let user_billing: std::collections::HashMap<String, Value> = base
    .iter()
    .filter(|m| user_ids.contains(m["id"].as_str().unwrap_or("")))
    .filter_map(|m| {
        let id = m["id"].as_str()?.to_string();
        m.get("billing").map(|v| (id, v.clone()))
    })
    .collect();
```

Inside `emit`, after built-in backfill and before `out.push(row)`:

```rust
if let Some(billing) = user_billing.get(id) {
    row["billing"] = billing.clone();
}
```

Update the live-row comments to say connection/catalog fields replace the user row whole, with `billing` as the sole policy exception.

- [ ] **Step 4: Verify GREEN and config regressions**

Run: `cargo test -p tango-core config::tests`

Expected: all config tests pass, including the unchanged host/key/price replacement assertions.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/config.rs
git commit -m "feat(core): retain model billing across gateway catalogs"
```

### Task 3: Zero marginal cost and free display grouping

**Files:**
- Modify: `crates/tango-core/src/cost.rs`
- Modify: `crates/tango-core/src/registry.rs`

- [ ] **Step 1: Write failing cost and grouping tests**

Append to `cost.rs`'s test module:

```rust
#[test]
fn free_and_quota_are_priced_zero_even_with_a_stale_price_table() {
    for kind in ["free", "quota"] {
        let bare = json!({"billing":kind});
        let stale = json!({"billing":kind,"cost":{"input":100.0,"output":500.0}});
        assert!(priced(&bare), "{kind}");
        assert!(priced(&stale), "{kind}");
        assert_eq!(cost_usd(&bare, &json!({"input":9000,"output":1000})), 0.0);
        assert_eq!(cost_usd(&stale, &json!({"input":9000,"output":1000})), 0.0);
        assert_eq!(estimate(&stale, 600_000, 8_192), 0.0);
    }
    assert!(!priced(&json!({"billing":"metered"})));
}
```

Append to `registry.rs`'s `free_needs_both_zero` test:

```rust
assert!(is_free_model(&json!({"billing":"free"})));
assert!(is_free_model(&json!({"billing":"quota","cost":{"input":1,"output":1}})));
assert!(!is_free_model(&json!({"billing":"metered","cost":{"input":0,"output":1}})));
```

- [ ] **Step 2: Verify RED**

Run each independently:

```sh
cargo test -p tango-core cost::tests::free_and_quota_are_priced_zero_even_with_a_stale_price_table
cargo test -p tango-core registry::tests::free_needs_both_zero
```

Expected: the first reports unpriced free/quota and nonzero stale-table costs; the second reports that quota with nonzero rates is not in the free group.

- [ ] **Step 3: Implement billing-aware pricing and grouping**

At the start of `priced`:

```rust
if crate::modelutil::billing_kind(spec) != crate::modelutil::BillingKind::Metered {
    return true;
}
```

At the start of `cost_usd`:

```rust
if crate::modelutil::billing_kind(spec) != crate::modelutil::BillingKind::Metered {
    return 0.0;
}
```

At the start of `registry::is_free_model`:

```rust
if crate::modelutil::billing_kind(m) != crate::modelutil::BillingKind::Metered {
    return true;
}
```

Update comments to define the display group as zero marginal cost, while a metered model with a zero table remains in that group and an unpriced metered model remains excluded.

- [ ] **Step 4: Verify GREEN and pricing regressions**

Run: `cargo test -p tango-core cost::tests && cargo test -p tango-core registry::tests`

Expected: all cost and registry tests pass, including the real billed-row formula test.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/cost.rs crates/tango-core/src/registry.rs
git commit -m "feat(core): account for free and quota models at zero cost"
```

### Task 4: Non-metered models bypass monetary budget gates

**Files:**
- Modify: `crates/tango-core/src/agent.rs:1491-1639,4927-5050`

- [ ] **Step 1: Write the failing budget test**

Add to `budget_gate_tests`:

```rust
#[test]
fn free_and_quota_bypass_historical_spend_until_metered_returns() {
    for kind in ["free", "quota"] {
        let mut a = agent_with(
            json!({"id":format!("m/{kind}"),"billing":kind}),
            vec![done(json!([{"type":"text","text":"ok"}]), "stop")],
        );
        a.lv().total_cost_usd = 999.0;
        a.lv().budget = crate::budget::Budget::default();
        let m = a.prompt("go", vec![], None, &mut |_| {}).unwrap();
        assert_eq!(m["content"][0]["text"], "ok", "{kind} must not pause on old spend");
        a.set_model(priced_model());
        let paused = a.prompt("paid", vec![], None, &mut |_| {}).unwrap();
        assert!(paused["content"][0]["text"].as_str().unwrap().contains("?choice"));
    }
}
```

- [ ] **Step 2: Verify RED**

Run: `cargo test -p tango-core agent::budget_gate_tests::free_and_quota_bypass_historical_spend_until_metered_returns`

Expected: the first free/quota request returns the budget pause `?choice` instead of `ok`.

- [ ] **Step 3: Bypass only the monetary gate for the selected non-metered model**

At the start of `check_budget`, before reading `Live`:

```rust
let billing_model = self.model();
```

Change the early return to:

```rust
if ignored || crate::modelutil::billing_kind(&billing_model) != crate::modelutil::BillingKind::Metered {
    return None;
}
```

Do not change `check_per_call`: `estimate` is already zero for free/quota after Task 3, while an unpriced metered model keeps its existing behavior.

- [ ] **Step 4: Verify GREEN and all budget gates**

Run: `cargo test -p tango-core agent::budget_gate_tests`

Expected: all budget tests pass; the metered return in the new test still pauses.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/agent.rs
git commit -m "feat(core): exempt free and quota models from spend gates"
```

### Task 5: Quota exhaustion uses the existing next-prompt failover lifetime

**Files:**
- Modify: `crates/tango-core/src/agent.rs:1181-1318,4322-4450`

- [ ] **Step 1: Write the failing same-round/next-round lifecycle test**

Add near `a_dead_balance_skips_to_the_next_model_for_the_process`:

```rust
#[test]
fn an_exhausted_quota_model_is_benched_this_prompt_and_retried_next_prompt() {
    let answer = |text: &str| Ok(done(json!([{"type":"text","text":text}]), "stop"));
    let tool = Ok(done(json!([{
        "type":"tool_call","id":"c1","name":"bash","input":{"command":"ls"}
    }]), "tool_use"));
    let mut a = rec_agent(
        vec![
            Err(ModelError::Other("m/a: HTTP 429 insufficient_quota".into())),
            tool,
            answer("from b"),
            answer("a recovered"),
        ],
        vec![json!({"id":"m/a","billing":"quota"}), json!({"id":"m/b"})],
    );
    assert_eq!(text_of(&a.prompt("go", vec![], None, &mut |_| {}).unwrap()), "from b");
    assert_eq!(a.model_stream.ids, ["m/a", "m/b", "m/b"], "the tool round stays on the fallback");
    assert!(a.skipped_ids().is_empty(), "quota exhaustion is not a process-permanent skip");
    assert_eq!(text_of(&a.prompt("again", vec![], None, &mut |_| {}).unwrap()), "a recovered");
    assert_eq!(a.model_stream.ids, ["m/a", "m/b", "m/b", "m/a"]);
}
```

- [ ] **Step 2: Verify RED**

Run: `cargo test -p tango-core agent::tests::an_exhausted_quota_model_is_benched_this_prompt_and_retried_next_prompt`

Expected: `m/a` enters the permanent skip list and the second prompt starts on `m/b`, failing both the skip assertion and final id sequence.

- [ ] **Step 3: Use spec-aware switch classification**

In `stream_model_with`, replace only the non-blocked error classification:

```rust
other => crate::modelutil::switch_for_model(&spec, &other.message()),
```

Keep `Blocked`, `Stop`, `Skip`, `Next`, abort, started-stream, pinned-model, and last-chain-member behavior unchanged.

- [ ] **Step 4: Verify GREEN and all chain tests**

Run: `cargo test -p tango-core agent::tests::a_dead_balance_skips_to_the_next_model_for_the_process && cargo test -p tango-core agent::tests::a_network_failure_tries_the_next_model_once_then_the_front_again && cargo test -p tango-core agent::tests::an_exhausted_quota_model_is_benched_this_prompt_and_retried_next_prompt`

Expected: all three pass; metered balance failures remain process-permanent and network failures retain their existing behavior.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/agent.rs
git commit -m "feat(core): retry exhausted quota models on the next prompt"
```

### Task 6: Do not internally retry explicit quota exhaustion

**Files:**
- Modify: `crates/tango-core/src/transport.rs:312-321,500-525,976-1168`

- [ ] **Step 1: Extend the fake gateway and write failing retry-count tests**

Add `Quota429`, `Rate429`, `QuotaEvent`, and `RateEvent` to `Script`. Their responses are:

```rust
Script::Quota429 | Script::Rate429 => {
    let body = if matches!(script.get(n), Some(Script::Quota429)) {
        "{\"error\":{\"code\":\"insufficient_quota\",\"message\":\"quota exhausted\"}}"
    } else {
        "{\"error\":{\"code\":\"rate_limit\",\"message\":\"too many requests\"}}"
    };
    let _ = write!(s, "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let _ = s.flush();
    break;
}
Script::QuotaEvent | Script::RateEvent => {
    let body = if matches!(script.get(n), Some(Script::QuotaEvent)) {
        "data: {\"error\":{\"code\":429,\"message\":\"insufficient_quota\"}}\n\n"
    } else {
        "data: {\"error\":{\"code\":429,\"message\":\"too many requests\"}}\n\n"
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let _ = s.flush();
    break;
}
```

Refactor `call` to delegate to a spec-taking helper:

```rust
fn call_spec(spec: Value) -> (Result<Value, StreamFail>, Vec<Value>, usize) {
    let req = json!({"system":"s","messages":[],"tools":[]});
    let abort = Arc::new(AtomicBool::new(false));
    let r = Request { spec: &spec, req: &req, retries: None, abort };
    let mut events = 0usize;
    let mut retries_seen = Vec::new();
    let out = stream(&r, &mut |_| events += 1, &mut |v| retries_seen.push(v));
    (out, retries_seen, events)
}

fn call(base: &str, retries: f64) -> (Result<Value, StreamFail>, Vec<Value>, usize) {
    call_spec(json!({"id":"t/m","api":"openai-completions","baseUrl":base,"apiKey":"k","retries":retries}))
}
```

Add:

```rust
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
```

- [ ] **Step 2: Verify RED**

Run each independently:

```sh
cargo test -p tango-core transport::tests::definite_quota_exhaustion_is_not_retried_but_an_ordinary_429_is
cargo test -p tango-core transport::tests::a_streamed_quota_error_is_not_retried
cargo test -p tango-core transport::tests::a_streamed_ordinary_429_is_retried
```

Expected: the first two report that definite quota responses consumed retries and made extra provider attempts; the ordinary streamed-429 control passes.

- [ ] **Step 3: Suppress only explicit quota retries**

In `post_json`'s `Err(ureq::Error::Status(code, res))` branch, after the existing non-retryable/exhausted-budget return and after reading `retry-after`, insert:

```rust
if crate::modelutil::billing_kind(spec) == crate::modelutil::BillingKind::Quota {
    let text = res.into_string().unwrap_or_default();
    if crate::modelutil::quota_exhausted(&format!("HTTP {code} {text}")) {
        return Err(fail(spec, url, code, &text, *attempt));
    }
}
```

Keep the ordinary `(format!("HTTP {code}"), ra)` result after this block. This deliberately inspects the body only for quota models; metered retry behavior and body handling stay unchanged.

In `stream_once`'s `fold.api_error()` arm, destructure `retry` as `mut retry` and before constructing `StreamFail` insert:

```rust
if crate::modelutil::billing_kind(spec) == crate::modelutil::BillingKind::Quota
    && crate::modelutil::quota_exhausted(&message)
{
    retry = "no";
}
```

- [ ] **Step 4: Verify GREEN and transport regressions**

Run: `cargo test -p tango-core transport::tests`

Expected: all transport tests pass; ordinary 429 still retries, while both initial and streamed definite quota errors make one attempt.

- [ ] **Step 5: Commit**

```bash
git add crates/tango-core/src/transport.rs
git commit -m "feat(core): avoid retrying exhausted quota responses"
```

### Task 7: Document and run the full regression gate

**Files:**
- Modify: `docs/reference.md:187-300,1150-1180`
- Modify: `docs/handbook.md:33-48,554-593`
- Modify: `docs/gateways.md:60-91`

- [ ] **Step 1: Update user-facing documentation**

In `docs/reference.md` "Model presets", add this exact example and rules:

```json
[
  {"id":"vendor/free-model","billing":"free"},
  {"id":"vendor/plan-model","billing":"quota"},
  {"id":"vendor/paid-model","billing":"metered"}
]
```

Document that omitted `billing` means `metered`; invalid values are rejected; free/quota have zero marginal cost with usage still recorded; free/quota do not trip monetary budget gates; explicit quota exhaustion uses fallback for the rest of the prompt and is preferred again next prompt; ordinary 429 and other errors retain existing behavior. Update the live-catalog paragraphs so `billing` is the sole user-policy exception to whole-row replacement. Update the budget section's zero-cost paragraph to distinguish free/quota from unpriced metered models.

In `docs/handbook.md`, update the quick-start replacement sentence and "When the model endpoint fails" with the same live-catalog exception and quota lifecycle. State that definite quota exhaustion is not internally retried, unlike ordinary 429.

In `docs/gateways.md` §4, document that only `billing` survives dynamic replacement; base URL, key, price, and other fields still do not.

- [ ] **Step 2: Run focused docs and whitespace checks**

Run: `cargo build -p tango-guard && target/debug/tango-guard docs-check && git diff --check`

Expected: `docs coverage ok` and no whitespace errors.

- [ ] **Step 3: Run the full core suite**

Run: `cargo test -p tango-core`

Expected: all tests pass with no failures. Do not count warnings as test failures, but do not introduce new compiler errors or clippy-specific suppressions.

- [ ] **Step 4: Review the final diff against the spec**

Run: `git diff main...HEAD --stat && git diff main...HEAD -- crates/tango-core/src docs/reference.md docs/handbook.md docs/gateways.md`

Check every spec section: configuration/default/validation, live overlay, free/quota accounting, budget bypass and return to metered, explicit quota classification, same-prompt fallback, next-prompt retry, transport retry suppression, and unchanged metered behavior.

- [ ] **Step 5: Commit documentation and any test-required corrections**

```bash
git add docs/reference.md docs/handbook.md docs/gateways.md crates/tango-core/src
git commit -m "docs(core): explain model billing kinds and quota recovery"
```

After this task, use `finishing-a-development-branch` to merge the verified branch locally into `main` without a PR, run the repository's push checks, push normally without force, and build the workspace plus standalone TUI release from a clean worktree. Do not stage unrelated `/Users/lucas/tango` changes.
