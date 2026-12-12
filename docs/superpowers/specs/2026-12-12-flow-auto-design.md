# Escalating hard work from a fast session

A session normally runs on the cheap end: `model` is one fast id, so `session_chain`
(`config.rs:479`, `:491`) yields a one-entry chain and every round starts **pinned**. The premise of
this design is that the model doing the work is the best judge of when it is out of its depth — but
only once it has evidence. A judge that has seen three failed commands knows something a judge that
has only read the user's prompt does not.

So the primary mechanism is **worker-initiated escalation upward**: the session model hands the hard
part to a stronger model. The pre-round router (`/flow auto`) is demoted to the secondary case — what
is knowable from the prompt alone. Self-assessment before the fact is unreliable; self-assessment
after repeated tool failures is not.

## Two ends and a default

Routing moves between config anchors, never between chain positions, so a pinned model never blocks
it.

- **Cheap end** — `groups.fast` (this machine: 5 ids, head `ruaara/qwen4-35b-a3b`).
- **Hard end** — `roles.thinking`, else `roles.plan`, else `groups.smart` (this machine:
  `roles.plan = "smart"`). Converging `roles.plan`, `discussModel` and this key onto one
  `roles.thinking` is the simplification this feature owes the config; until it lands, read
  `roles.plan` and do not invent a parallel key.
- **Default gear** — the session model and its `efforts[id]`: where a round starts and what it returns
  to.

Every answer the router gives is relative — `keep | up | down` — and never names a model, so the
decision prompt carries no catalog and a hallucinated id can't be silently dropped by
`model_chain` (`config.rs:446`).

| Default gear sits | up means | down means |
| --- | --- | --- |
| at or below the cheap end | the hard end | `keep` |
| at or above the hard end | `keep` | the cheap end |
| in neither group | inert: the level degrades to `on`, no badge |

## Phase B — a harder sub-agent exists (config and prompt only, no code)

`SubAgentDef` (`task.rs:8-14`) already carries `model: Option<String>`, and the sub-agent's model
resolves as `def.model` else `roles.subagent`, through `model_chain` (so a group name keeps its
fallback order), minus ids this process has skipped (`host.rs:1132-1158`). The only reason a fast
session cannot escalate today is that no definition points up: on this machine
`roles.subagent = "fast"`, so delegation goes **sideways**.

Add one definition to `subAgents`:

```json
{"name":"reasoner","description":"the hard part: multi-file root cause, a design decision with more than one defensible answer, or reasoning you are not confident about. Stronger model, slower and dearer — use it when the work is genuinely above the session model, not for ordinary lookups.","model":"smart"}
```

Nothing else is needed for the model to see it: the `task` tool's own description is generated from
the roster (`host.rs:249` → `crate::task::description(&all_sub_agents(&self.sub_agents))`), so a new
definition is advertised with no schema change and no rebuild.

Phase B is deliberately first because it is **measurable before it is code**: does a fast model
actually hand work up when it should, and how often does it do so needlessly? That answer decides
whether A and C are worth building.

The triggers to teach (work prompt / `system_suffix`, the lane `serve.rs:2441` already uses):

- the same command or tool call has failed twice with the same error;
- N reads/greps into a subsystem and the cause is still not located;
- the task needs a judgment call across modules, or there is more than one defensible way;
- the work needs a conclusion the model would have to hedge on.

State the bias plainly in the prompt: a model tends to overestimate itself, so the failure mode to
design against is *not escalating*, and the second failure mode to design against is outsourcing
routine lookups that the cheap end does fine.

## The harness nudge (the fix for confidence bias)

A worker that must volunteer its own weakness will under-use the door. So the harness counts and
reminds, using signals it already has:

- identical tool errors twice in a row, or a tool call repeating after a failure;
- repeated-read spin — the same predicates `relieve_spin` uses today (`spin::trailing`,
  `read_marks`, `agent.rs:935`, `:980`);
- turns spent in the round against a threshold well below `max_turns` (64, `agent.rs:414`).

At a turn boundary (`agent.rs:1236`) append one wait note naming the option:
`已连续失败 3 次 — 可用 task{agent:"reasoner"} 或 /flow auto model 上交难点`. Deterministic, free,
no extra call, and it turns a self-assessment problem into a reminder. Do **not** auto-escalate from
the nudge: the model still decides, so an idle round changes nothing from today's behaviour.

## Phase A — `task` names the model (small code)

Today the LLM cannot say "this one on smart": the `task` schema
(`host.rs:246-255`) offers `agent`, `description`, `prompt`, `background` only.

- Add `"model": {"type":"string","description":"A configured group or model id. Only upward: a target below the session's own model is refused."}`
  to that schema, resolved in `run_task`/`host.rs:1140` as **explicit arg > `def.model` >
  `roles.subagent`**, through `model_chain`, keeping the existing `skipped` filter
  (`host.rs:1146-1158`) so an exhausted model is not a target.
- **Up-only.** The resolved id must be the hard end or sit inside its chain. A request to run a
  sub-agent on something cheaper than the session model is refused with one line, because that lever
  belongs to the user, not to a model trying to avoid difficulty.
- A bad selector is a tool error naming the reachable ends. Never fall back to the session model
  silently — a silently-degraded sub-agent is indistinguishable from a genuinely weak answer.
- Permissions do not widen: a non-readonly sub-agent is still gated by
  `toolbox::writes_workspace`/`sub_agent_readonly` (`toolbox.rs:26`) and by plan's veto
  (`host.rs:710`). Escalation buys capability, never authority.

## Phase C — handing over the round (later, and only if A is not enough)

`escalate{reason}` moves the main line itself: `chain_over = hard end` (`agent.rs:377`),
`live.model = chain[0]`, subsequent turns of **this** round run on the stronger model. It has no
handoff loss, and it is last for good reasons:

- the prompt cache after the switch point is void;
- ownership must be shown, not guessed — the transcript has to say which turns belong to whom
  (precedent for the marker exists: `[reviewer · session ab]`, asserted in `agent.rs:2295`);
- restore must happen at **round end**, not at the function's return like `flow_plan`
  (`agent.rs:1422-1424`), or an escalation leaks into the next round and breaks the baseline rule;
- effort compatibility: `stream_model_with` deletes an `effort` the new model lacks
  (`agent.rs:817-820`), which today means a mid-round switch silently loses the user's setting.
  Report the **effective** effort, never the requested one (`begin_discuss` already handles this
  shape, `serve.rs:2289`).

Reuse the existing announcement channel rather than inventing one: `model_switch` with a `why`
(`agent.rs:998`).

## The router, narrowed: `/flow auto`

Four cumulative levels; `auto model` includes the effort lever and cannot be had without it.

```
/flow off          no pre-round call, no gear change            (default)
/flow on           plan? yes|no                                  (today)
/flow auto         plan? + effort this round                     (== auto effort)
/flow auto model   plan? + effort + which model runs the round
```

Bare `/flow` reports the level in force and changes nothing (the pattern bare `/discuss` uses,
`serve_more.rs:150-160`); today's reply `{"on": …}` (`serve_more.rs:146`) gains `level`.

This call decides only what is visible in the prompt — the criteria `flow_decide` already states at
`agent.rs:1363` (a design choice, a change crossing modules, more than one reasonable way). Anything
discovered *while working* is escalation's job, not the router's; keeping that line sharp is what
stops the two mechanisms from duplicating each other.

- One call per round, inside `flow_decide` (`agent.rs:1354`), which `flow_plan` (`:1399`) already runs
  at the top of `prompt_loop` (`:1233`) just after `settle_session()` (`:1157`, `:727`) put the round
  back on the chain head. That is the hook; it needs no new call site. Three lines out:
  `plan: yes|no`, `effort: keep|up|down`, `model: keep|up|down`. One parser change
  (`flow_wants_plan`, `agent.rs:44`): first line per key, missing key means `keep`.
- The call itself runs on the **cheapest usable model** — the session model when it is at or below
  the cheap end, otherwise the head of `groups.fast`. `flow_decide` currently runs on the session
  model and never walks a group (`docs/reference.md:318-323`); using an expensive model to decide
  whether to spend one is self-defeating, so that sentence and its test change together.
- Unparseable answer, failed call, abort, missing anchor → `keep`, and the round runs exactly as
  today (`agent.rs:1375` already treats a failed decision as "no"). Routing must never become a new
  way to break a round.
- `up`/`down` move one **index** in `reasoning::efforts_for` (`reasoning.rs:99`), clamped. Never a
  level name: the ladders differ per family (`qwen → [low,medium,xhigh]`, `glm 5.3+ → [low,high,max]`,
  `kimi`/`deepseek`/`minimax → []`), so a `medium` may not exist on the model in hand.
- `efforts_for()` < 2 levels → the effort lever is inert: silent, no badge, no log entry. Reuse the
  boot filter at `serve.rs:657`. Note for the docs: `reasoning::effort_note` (`reasoning.rs:7`) shows
  effort is also a prompt lever where there is no native thinking budget, so coverage is wider than
  "reasoning models only".
- Hard end unreachable (one model configured) → `auto model` behaves as `auto`.
- When `auto` is entered and the default gear is already at or below the cheap end, reply with one
  honest line: effort alone will not reach the price spread — `auto model` does that. On a
  `model: …/qwen3.8-flash` session, `auto effort` changes thinking depth only.

## Baseline protection — the rule that must not bend

`efforts[id]` is the user's hand-tuning, not the router's scratchpad: this machine says
`{"tkhub/claude-opus-5-5":"low","zhipu-plan/glm-5.4":"low","ruaara/qwen4-35b-a3b":"high"}` — a strong
model deliberately kept cheap. If automation wrote that back, the user would find their tuning edited
by a robot, and no saving pays for that.

- A round-level change uses the save/override/restore triple already proven by `flow_plan`
  (`agent.rs:1407-1424`), but restored at **round end**.
- Nothing persistent changes: no write to `config.model`, `config.efforts`, `config.groups` — none of
  the `serve_cmds.rs:927-941` path.
- A manual `/effort`, `/model`, or an explicit `/flow on` outranks automation for the rest of that
  round. Manual beats automatic, always.

## Interaction with plan, discuss, failover

Fixed order, resolved per round:

1. **`/discuss` open** — hands off. `begin_discuss` (`serve.rs:2252`) owns
   `model/chain/group/effort` and the person chose that model; no decision call is spent while a
   discussion is open (same lane as the suppressed prediction job, `serve.rs:2465`).
2. **`/plan` on** — `roles.plan` still switches model for the plan text (`serve_cmds.rs:765-802`),
   and the veto (`host.rs:710`) is untouched. Escalation buys capability, not authority.
3. **Failure-driven failover** (`modelutil::switch_kind` → `Switch::{Stop,Next,Skip}`,
   `agent.rs:852-869`) wins over any chosen target: a model that errored this process is not
   reachable by escalation or by the router.
4. **Escalation / the router** — only then, and escalation before the router when both fire, since
   escalation is the user-authorized, evidence-based half.

## Protocol, persistence, logs

`live.flow` (`agent.rs:328`) becomes an enum, not a bit:

```rust
pub enum Flow { Off, Plan, Auto, AutoModel }   // wire: "off" | "on" | "auto" | "auto-model"
```

- `session.rs:289 set_flow` appends `{"kind":"flow","level":"auto"}` and **keeps writing `on`**
  (`level != "off"`), so `flow_on` (`session.rs:366`) and every existing log still restore. Resume
  prefers `level`, falls back to `on`. The same non-breaking trick the discuss route used for
  mode-only records.
- `hello` (`serve.rs:1999`) keeps `"flow": <bool>` for TUI/`tango-client`/desktop (`app.rs:23754` reads
  a bool) and adds `"flowLevel": "<string>"`. Do not repurpose the boolean.
- The serve command `flow` (`serve_more.rs:129-147`) accepts `off|on|true|false|auto|auto model` in
  `on` (the TUI passes the whole remainder as `on`, `app.rs:7468-7470`); unknown words keep the
  current failure shape, extended to list the levels.
- One log entry per round that changed a gear and per escalation, ids only, never a provider key
  (the discipline `discuss_route` states at `agent.rs:333-337`):
  `{"kind":"gear","effort":"up","from":"high","to":"max","model":"keep","reason":"…"}` /
  `{"kind":"escalate","to":"reasoner","target":"smart/…","reason":"…"}`. This is what answers
  "why was that round slow/expensive" afterwards — the reason field is not optional, because an
  unexplained gear change reads as flakiness.

## UI

- Same badge strip as `✎discuss {model} → {back}` (`app.rs:16485`) and the `flow` segment
  (`app.rs:23754`): `⚙auto effort` / `⚙auto model`, and while off-baseline `high → max (本轮)`.
- Announce a gear change or a handover the moment it happens, in the `model_switch` line style, and
  name the gear in the recap. Silence is the failure mode to avoid: quality drift with no explanation
  is blamed on the product.
- A sub-agent that ran on the hard end is labelled in its result block, like the reviewer prefix.
- `/flow auto` replies `{level, cheapEnd, hardEnd, effortLevels, note}` so the TUI needs no new
  knowledge to render it.

## Status

Done on `main`: **the decision call no longer runs on the session model.** `flow_decide` asks the
cheap end (`cheaper_decision`, `groups.fast` through `cheap_chain`, skipped ids passed over), retries
once on the session model when that cheap call fails, and always restores the session model before
the round runs; `docs/reference.md` and the handbook row were rewritten with it, and the tests
`the_flow_decision_runs_on_the_cheap_end`, `a_dead_cheap_end_still_asks_the_session_model` and
`the_cheap_end_only_buys_when_the_session_is_outside_it` pin it. So the "Decision cost" bullet under
Tests below is already met, and the ladder has no cost regression waiting in it.

Not built: the ladder itself (`/flow auto`, `auto model`), the nudge, and phases B/A/C.

Also done, in the same lane: the **other quiet calls were audited against this rule, and they did
not all move** — there is no single "cheap-end" policy to apply, because each question is priced
differently:

| quiet call | model it runs on | why |
| --- | --- | --- |
| `/flow` yes/no (`flow_decide`) | cheap end | a wrong answer costs one unneeded plan |
| next-reply prediction (`serve_predict.rs`) | cheap end | it guesses the *human*, over the last few messages; a wrong guess is an ignored chip |
| warm keep-alive (`serve_tools.rs`) | **session model, required** | its whole job is keeping that model's provider prompt cache warm; a cheap-end ping warms a cache no round hits and turns a saved call into a paid miss |
| `/goal` done-check (`serve_more.rs`) | session model | it rides the full context to judge work the session model itself claims; a wrong YES stops the autopilot, a wrong NO spends a whole round — once per round, not per turn |
| compaction summary (`summarize`) | session model | the summary is what the dropped context becomes; a cheap one loses facts no later round can recover, and it is rare |

`stream_model_quiet_cheap` is the shared helper for the two that move (cheap end first, one retry on
the session model, session model restored after); the three that stay each carry their reason as a
doc comment at the call site, so a later agent does not "unify" them by mistake.

## Tests

- **B**: the roster reaches the model — assert a `task{agent:"reasoner"}` request's model id comes from
  `roles`/`groups`, not `roles.subagent`; assert a group name keeps its chain order and that a
  `skipped` id is bypassed.
- **A**: `model` arg > `def.model` > `roles.subagent`; downward target refused; unknown id errors with
  the reachable ends named and does **not** run on the session model; plan/readonly unchanged for the
  sub-agent; `background` still limited to read-only agents (`task.rs:150`).
- **Nudge**: two identical tool errors produce exactly one note; the note never changes the model or
  effort by itself; no note when the hard end is unreachable.
- **Router**: `auto` == `auto effort`; `auto model` changes effort *and* model; `on` changes neither.
  Default at cheap end → `up` reaches the hard end and `down` is a no-op; default at hard end → the
  mirror. Assert the **model/effort used by the first request**, not the displayed name.
- **Decision cost**: the decision call runs on the cheap end even when the session model is a hard-end
  id (this is the test that replaces the "stays on the session model" claim).
- **Baseline**: after a round that raised effort and switched model, `config.efforts` and
  `config.model` are byte-identical to before, and the next plain round starts from the user's values.
- **Degradation**: `efforts_for() < 2` → no change, no error; one model configured → model lever inert;
  failed or aborted decision → round unchanged, no gear leak.
- **Precedence**: nothing moves while `/discuss` is on; plan still vetoes writes on a routed model; a
  `skipped` model is never a target; manual `/effort` mid-round wins.
- **Compat**: old `{"kind":"flow","on":true}` resumes as `Plan`; `hello` keeps boolean `flow`;
  `flow: on|off` still parses.
- **Guards**: the new level and argument forms land in `docs/reference.md` ("Workflow modes", "Serve
  protocol", the `config.json` keys table), `docs/handbook.md`, and the `SLASH` list
  (`app.rs:1386`) — `docs-guard` and `docs-check` enforce it.

## Rollout

`B → nudge → A → auto (effort) → auto model → C`. Each step is measurable and each earns the next:
B costs nothing but a config entry and answers whether a fast model escalates at the right times;
the nudge fixes the one known bias in that answer; A generalizes B once the roster's own labels stop
being enough; the router then covers the opening-judgment case B cannot see; C only if the first four
leave a visible residue of rounds that should have changed hands entirely.

## Out of scope

No automatic entering or leaving of `/discuss` — that exchange is something a person asks for.
No automatic `/plan`: it is a permission boundary. No budget or cost-ceiling routing
(`Live.total_cost_usd`, `agent.rs:324` is a fine future `down` signal, not part of this). No mid-round
*automatic* model change without the model or the user asking for it — the round boundary and the
escalation call are the only doors. No sub-agent asking for a cheaper model.
