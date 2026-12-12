# Round-level effort and model routing (`/flow auto`)

`/flow` already asks a model one question at the start of a round: does this prompt need a written
plan? This spec widens that same call to decide the round's *gear* as well — how hard the model should
think, and, one rung further, which model runs the round. It adds no new mode: routing is a stricter
form of `/flow`, and the authority to change gears comes from the user typing `auto`, not from a config
file. The plan call, the badge and the session log for this already exist; only the decision's output
grows.

## Why the gear lives under `/flow` and not beside it

- `/flow` is already documented as "a user prompt starts with one short call and no tools"
  (`docs/reference.md:317-330`). Round-start self-routing is the same contract with one more line of
  output; a new slash command or a fourth place that pins a model would be strictly more surface.
- The bare word `auto` is taken by the permission mode (`serve.rs:2743`, `MODE_CYCLE` in
  `tui/src/app.rs:11061`). `auto` as a *permission* means "stop asking"; `auto` as a *gear* means "pick
  the model". Only the second word of `/flow auto` can keep those apart, so the subcommand form is
  required, not merely convenient.
- Pinned models are the normal case, not the exception: a `model` value containing `/` resolves to a
  one-entry chain (`config.rs:446`, `config.rs:491`), so every session that sets `model` to an id — which
  is the documented default and this author's own config — starts "pinned". A design that yields to a
  pinned model never routes at all. Therefore **the pinned model is not a veto; it is the default gear.**

## The ladder

Four strictly cumulative levels. Each includes everything to its left; there are no combinations.

```
/flow off          no pre-round call, no gear change            (default)
/flow on           plan? yes|no                                  (today's behaviour)
/flow auto         plan? + effort for this round                 (== /flow auto effort)
/flow auto model   plan? + effort + which model runs the round
```

`/flow auto` is an alias for `/flow auto effort`; `/flow auto model` implies the effort lever and cannot
be had without it. A bare `/flow` reports the level in force and changes nothing, the way a bare
`/discuss` does (`serve_more.rs:150-160`); today it replies `{"on": …}` (`serve_more.rs:146`) and gains
`level`.

## Anchors: two ends, one default

Routing moves between named config anchors, never between chain positions, so it works whatever
`model` points at.

- **Cheap end** — `groups.fast`.
- **Hard end** — `roles.plan` first, then `roles.thinking`, then `groups.smart`. Convergence of
  `roles.plan` / `discussModel` / the router onto one hard-end key is the reduction this feature owes
  the config; until that lands, the router reads `roles.plan` (already resolved by
  `flow_plan_chain`, `agent.rs:1379`) and does not invent a third key.
- **Default gear** — the session's current model and its persisted `efforts[id]`. This is the level a
  round starts in and returns to.

The router's answer is always *relative*: `keep | up | down`. It never names a model, so the decision
prompt carries no catalog, and a hallucinated id cannot reach `model_chain` and be silently dropped
(`config.rs:446`).

| Default gear sits | up means | down means |
| --- | --- | --- |
| at or below the cheap end | the hard end | `keep` |
| at or above the hard end | `keep` | the cheap end |
| in neither group | `keep` for both ends: the level degrades to `on` |

## The decision call

One call per round, no more. It runs after `settle_session()` (`agent.rs:1157`, `:727`) and before
`prompt_loop` (`agent.rs:1199`), inside the existing `flow_decide` (`agent.rs:1354`): tools empty,
`maxTokens` 256, `effort` removed. Its system text (`agent.rs:1363`) gains two lines and the parser
(`flow_wants_plan`, `agent.rs:44`) becomes a small three-key reader that takes the **first** line of
each key, ignores bullets/fences as it already does, and defaults every missing key to `keep`/`no`.

```
plan: yes|no
effort: keep|up|down
model: keep|up|down
```

- `plan:` is unchanged in meaning.
- The call itself always runs on the **cheapest usable model** — the session model when that is at or
  below the cheap end, otherwise the head of `groups.fast`. `flow_decide` currently runs on the session
  model and never walks a group (`docs/reference.md:318-323`); using an expensive model to decide whether
  to use an expensive model is self-defeating, so this sentence changes, and the test that pins it does
  too.
- A failed call, an unparseable answer, an aborted session or a missing anchor means `keep` for the
  missing dimension and the round runs exactly as it does today (`agent.rs:1375` already returns false
  on error; the same principle extends to the new keys). Routing must never become a new way to fail a
  round.
- Decisions are made once per round and never revised mid-round, with one exception: an upgrade holds
  for the whole round, and a *downgrade* only happens at a round boundary. `settle_session` restarts the
  chain on every prompt, so mid-round switching would fight the failure-driven failover in
  `stream_model_with` (`agent.rs:769-869`) and throw away the prompt cache.

## Baseline protection — the rule that must not bend

`efforts[id]` is the user's hand-tuning, not the router's scratchpad. On this machine the config already
says `{"tkhub/claude-opus-5-5":"low","zhipu-plan/glm-5.4":"low","ruaara/qwen4-35b-a3b":"high"}` — a
strong model deliberately set cheap. If a router wrote that back, the user would find their tuning
changed by a robot the next morning, and no amount of savings pays for that.

- A round-level change uses the save/override/restore triple already proven by `flow_plan`
  (`agent.rs:1407-1424`): `chain_over` (`agent.rs:377`), `live.model`, `live.effort`,
  `live.system_suffix` are saved, overridden, and restored before the round ends.
- The router **never** writes `config.model`, `config.efforts`, or `config.groups` — none of the
  persistence path in `serve_cmds.rs:927-941`.
- `up`/`down` move one **index** in the ordered list returned by `reasoning::efforts_for`
  (`reasoning.rs:99`), clamped at both ends. They never name a level: the ladders are per family and not
  uniformly spaced (`qwen → ["low","medium","xhigh"]`, `glm 5.3+ → ["low","high","max"]`,
  `kimi`, `deepseek`, `minimax → []`), so a named `medium` can be nonexistent on the model in hand.
- An explicit `/effort <level>` or `/model <id>` during the round ends the router's hold for the rest of
  that round; the next round may decide again. A manual choice outranks an automatic one, always.

## No-ops and degradation (silent, never an error)

- `efforts_for()` yields fewer than two levels (the `[]` cases above) → the effort lever has nothing to
  do: no badge, no log entry, `keep`. Non-reasoning models are the common case here, and
  `reasoning::effort_note` (`reasoning.rs:7`) shows effort is a prompt lever on models without a native
  thinking budget, so coverage is wider than "reasoning models only" — worth stating in the docs.
- Only one model configured, or cheap end == hard end → the model lever is inert; `/flow auto model`
  behaves as `/flow auto`.
- `/flow auto` while the session's default gear is already at or below the cheap end replies with one
  teaching line: the effort lever will only change thinking depth; to switch models by difficulty, run
  `/flow auto model`. Honest, because on such a config the savings of `auto effort` are small — the real
  spread is between `qwen3.8-flash` and an opus-class hard end.
- The boot-time filter that drops an effort the model rejects (`serve.rs:657`) is reused verbatim for
  the router's candidate level.

## Interaction with plan, discuss and failover

Fixed order of precedence, resolved at round start and not renegotiated within the round:

1. **`/discuss` in progress** — hands off. `begin_discuss` (`serve.rs:2252`) owns
   `model/chain/group/effort`, and the borrowed model was chosen by the person; the router does not
   override it and does not spend a decision call while a discussion is open (same lane as the
   suppressed prediction job, `serve.rs:2465`).
2. **`/plan` on** — plan's own `roles.plan` switch for the plan text stays as today
   (`serve_cmds.rs:765-802`), and the plan veto (`host.rs:710`) is untouched: routing decides gears,
   never permissions. In plan, the router may change the gear of the *research* round but never unlocks
   a tool.
3. **Failure-driven failover** (`modelutil::switch_kind` → `Switch::{Stop,Next,Skip}`,
   `agent.rs:852-869`) wins over routing: a model that errored or was skipped this process is not a
   routing target. `down`/`up` resolve through `model_chain` so a whole group's exhaustion is handled by
   the existing code, not new code.
4. **The router** — only then.

`/flow review` and `flow_review_now` (`agent.rs:1483`, `:1519`) are unchanged: the reviewer runs on the
sub-agent's model, not the routed one.

## Persistence and protocol

`live.flow` (`agent.rs:328`) becomes an enum, not a bit:

```rust
pub enum Flow { Off, Plan, Auto, AutoModel }   // wire: "off" | "on" | "auto" | "auto-model"
```

- `session.rs:289 set_flow` appends `{"kind":"flow","level":"auto-model"}` and **keeps writing `on`**
  (`level != "off"`), so `flow_on` (`session.rs:366`) and every old log line still restore. Resume prefers
  `level`, falls back to `on`. Same non-breaking trick the discuss route used for its `mode`-only records.
- `hello` (`serve.rs:1999`) keeps `"flow": <bool>` for existing clients (TUI, `tango-client`, desktop) and
  adds `"flowLevel": "<string>"`. Do not repurpose the boolean as a string: `tui/src/app.rs:23754` and
  every protocol client read it as a bool.
- The serve command `flow` (`serve_more.rs:129-147`) accepts `off|on|true|false|auto|auto model` in `on`
  (the TUI passes the whole remainder, `app.rs:7470`); an unknown word keeps the current `flow: on or off`
  failure shape, extended to list the levels.
- One session-log entry per round that changed a gear, mirroring `set_model` (`session.rs:284`):
  `{"kind":"flow_gear","effort":"up","from":"high","to":"max","model":"keep","reason":"…"}`, ids only —
  never a provider key, exactly as `discuss_route` is careful about (`agent.rs:335-337`). This is what
  answers "why was that round expensive" afterwards.

## UI

- Badge in the same strip as the existing `✎discuss {model} → {back}` (`app.rs:16485`) and the `flow`
  flag (`app.rs:23754`'s test asserts both segments): `⚙auto effort` / `⚙auto model`, and while a round
  is off-baseline `medium → high (本轮)` / `fast → smart (this round)`.
- A gear change is announced on screen the moment it happens, in the same understated line style as
  `model_switch` (`agent.rs:796`), and the round's recap names the gear used. Silence is the failure mode
  to avoid: a user who sees quality drift with no explanation blames the product, not the prompt.
- `/flow auto`'s reply carries `{level, cheapEnd, hardEnd, effortLevels, note}` so the TUI needs no new
  knowledge to render it.

## Tests

- Ladder: `auto` == `auto effort`; `auto model` changes effort *and* model; `on` changes neither.
- Anchors: default at cheap end → `up` reaches the hard end and `down` is a no-op; default at hard end →
  the mirror. Assert the **model used by the first request of the round**, not the displayed name — the
  discuss spec's acceptance rule applies here too.
- Baseline: after a round that raised effort and switched model, `config.efforts` and `config.model` are
  byte-identical to before, and the next plain round starts from the user's values.
- Degradation: `efforts_for() < 2` → no change, no error; one model configured → model lever inert; bad
  selector → decision failure runs the round unchanged; aborted decision → no gear leak.
- Precedence: router does nothing while `/discuss` is on; `/plan` still vetoes writes with a routed model;
  a `skipped` model is never a target.
- Manual override: `/effort` or `/model` mid-round wins; the next round decides again.
- Compat: an old log with `{"kind":"flow","on":true}` resumes as `Plan`; `hello` still carries boolean
  `flow`; the `flow` command still accepts `on|off` only as before.
- `tango-guard`: the new `flow` argument form and `flowLevel` go in `docs/reference.md` ("Workflow modes",
  "Serve protocol", the `config.json` keys table) and `docs/handbook.md`; the `SLASH` list
  (`app.rs:1386`) and `/flow` completion gain `auto`.

## Out of scope

No automatic entering or leaving of `/discuss` — the confirmation exchange is something a person asks
for, and auto-triggering it turns the `理解正确，请执行` row into noise. No automatic `/plan`: it is a
permission boundary, and trust in it is worth more than the tokens. No mid-round upgrade on tool failure
(a quality-driven ladder, unlike today's error-driven one) — that is a separate proposal against
`walk_chain`. No cost ceiling or budget-based routing; `Live.total_cost_usd` (`agent.rs:324`) is a fine
signal for a later `down` rule but not for this round.
