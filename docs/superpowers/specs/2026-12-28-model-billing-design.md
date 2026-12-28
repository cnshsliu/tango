# Model billing kinds design

Date: 2026-12-28
Status: approved design, awaiting written-spec review

## Goal

Let a `~/.tango/models.json` row declare how its model is charged and, for a quota plan, how an exhausted quota affects model failover:

- `free`: unlimited use with zero marginal cost.
- `quota`: zero marginal cost while the provider accepts requests; an explicit exhausted-quota response benches the model for the rest of the current prompt, and the next prompt tries it first again.
- `metered`: ordinary pay-per-use billing; this is the default and preserves current behavior.

The word **round** here means one `Agent::prompt_with_kind` call, including all of its model/tool round trips. It does not mean one HTTP request.

## Configuration

Each model row accepts an optional string field:

```json
[
  { "id": "vendor/free-model", "billing": "free" },
  { "id": "vendor/plan-model", "billing": "quota" },
  { "id": "vendor/paid-model", "billing": "metered" }
]
```

Omitting `billing` means `metered`. Only `free`, `quota`, and `metered` are valid. An invalid value in `models.json` is a load error naming the model id, field, file, and accepted values; silently treating a typo as pay-per-use would be unsafe.

No new secret, environment variable, serve command, frame, slash command, or UI control is introduced. Existing model rows and local zero-cost rows continue to load without annotation.

## Gateway catalog overlay

A keyed gateway's cached `/models` row currently replaces a same-id `models.json` row whole. That remains true for connection and catalog fields, with one deliberate policy exception: a user row's valid `billing` value is retained on the fetched row with the same id.

Without this exception, the feature would work only for offline/custom rows and would disappear for tknet, TokenHub, and Ruaara as soon as their live catalog loaded. Other user fields are not backfilled, and the gateway files are never rewritten.

## Cost and budget behavior

`free` and `quota` both mean **zero marginal cost**, not missing price information:

- token usage and request counts are still recorded;
- their computed request cost is zero even if a stale/nonzero `cost` table is present;
- they are considered priced for `costPriced` and display zero cost rather than `unpriced`;
- they do not add to the session or round monetary totals;
- while one is the selected model, the monetary warn/pause gate and per-call estimate do not block its requests;
- switching back to `metered` restores the normal gate against the retained historical metered spend.

Existing `metered` pricing, CNY conversion, long-prompt tiers, cache rates, and budget behavior remain unchanged. `free` does not bypass timeouts, tool-round limits, permissions, or provider-side rate limits.

## Error classification and failover

Add a narrow, testable classifier for an **explicit exhausted-quota response**. It recognizes provider text such as `insufficient_quota`, quota/credit/balance exhaustion, HTTP 402, and usage-limit exhaustion. It must not classify an ordinary 429/rate limit, invalid key, unknown model, invalid request, context overflow, timeout, or 5xx response as quota recovery.

For a `billing: "quota"` model, an explicit exhausted-quota response has these semantics:

1. Do not spend the transport's internal retry budget on that response, including when its HTTP status is 429. An ordinary 429 without exhausted-quota evidence retains the existing retry behavior.
2. When another chain member exists, use the existing `Switch::Next` path rather than `Switch::Skip`. The failed model is not added to the process-wide `skipped` list.
3. The fallback remains the current model for subsequent model/tool round trips in this prompt, so the exhausted model is not called again in the same prompt.
4. At the next `prompt_with_kind`, the existing `settle_session()` selects the first non-permanently-skipped chain member. Because the quota model was never permanently skipped, it is preferred again and a successful response resumes normal use.
5. With no fallback, return the provider error; the next prompt still retries because nothing was permanently skipped.

This reuses the current failover lifetime instead of adding a second round-scoped skip store. Manual `/model` changes and one-shot/discuss routing keep their existing precedence.

`free` has no special recovery rule: if a provider contradicts the `free` declaration with an account/quota failure, the existing error classifier handles it. `metered` also retains the existing permanent `Switch::Skip` behavior for dead balance, rejected credentials, and missing models.

## Implementation boundaries

- `modelutil`: billing-kind parsing and spec-aware error/switch classification; quota-exhaustion detection stays independent of transport.
- `transport`: suppress internal retries only for an explicit exhausted-quota response on a quota model, for both initial HTTP responses and stream error events.
- `agent`: choose the switch action with the current model spec; no new persistent or shared round-skip field.
- `cost` and the existing budget call site: zero-cost/priced behavior and bypass of monetary gates for non-metered models.
- `config`: validate `models.json` and preserve the user's `billing` policy across live catalog folding.
- `registry`: zero-marginal-cost grouping must agree with the new billing semantics where it currently infers free solely from a zero price table.
- Documentation: `docs/reference.md`, `docs/handbook.md`, and `docs/gateways.md` describe the field, defaults, live-catalog exception, cost behavior, and retry/failover semantics.

No broad refactor of model loading, fallback, billing display, or sub-agent routing is part of this feature.

## Test plan

Use test-first changes and watch each new test fail before its implementation:

1. **Configuration**: omitted value defaults to metered; all three explicit values load; invalid values produce a named error; a user's `billing` survives same-id live catalog folding while other replacement rules stay intact.
2. **Cost**: free and quota have zero cost with or without a price table and report priced; metered keeps the existing formula, including tiers and cache pricing; non-metered models do not trip the monetary gate, which still applies after returning to metered.
3. **Classification**: explicit quota exhaustion is distinguished from ordinary 429, invalid credentials/request, unknown model, timeout, and 5xx; free and metered keep their existing switch behavior.
4. **Agent lifecycle**: a quota primary fails with exhausted quota, a fallback answers, a subsequent tool round stays on that fallback, and the next prompt tries the quota primary first again. The quota id never enters the permanent skip list. The existing metered permanent-skip test remains green.
5. **Transport**: a definite quota-exhaustion 429 on a quota model makes one provider attempt; an ordinary 429 keeps the configured retry count and backoff behavior. Stream error events follow the same distinction.
6. **Regression and docs**: focused `tango-core` tests, the full `cargo test -p tango-core` suite, and `tango-guard docs-check` pass. There is no UI layout change to screenshot.

## Acceptance criteria

- A user can annotate any ordinary or gateway-backed model with one of the three billing kinds.
- Free/quota use never invents a monetary charge and cannot be blocked merely by historical metered spend while selected.
- Explicit quota exhaustion causes one attempt, fallback for the remainder of the prompt, and priority retry on the next prompt.
- Permanent failures and ordinary transient failures keep their existing behavior for non-quota models.
- Existing configurations require no migration and retain metered semantics by default.
