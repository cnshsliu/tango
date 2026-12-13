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

## 术语 / Terms

The canonical bilingual table is `docs/reference.md` → *Workflow modes* → 中英对照. These are the only
words this design uses:

| 中文 | English | used here for |
| --- | --- | --- |
| 上交 | escalate / hand off | phases B / A / C — the worker moving hard work up |
| 上交提醒 | nudge | built: the harness counts its own stumbles and names the door — see *The harness nudge* |
| 按难度自动 | round routing | the `/flow auto` and `/flow auto model` levels |
| 档位 | effort level | what 按难度自动 moves — the word already belongs to `/effort` |

Two names are deliberately **not** used:

- **自动档位** for a routing level. `档位` is the model's effort level throughout the UI today
  (`/effort [档位|off]`, `这个模型没有可选档位`, `档位随当前模型而定`); borrowing it would make
  "按难度自动调档位" unreadable. The split is: 档位 is the lever, 按难度自动 is what moves it.
- **自动** unqualified. The permission mode's `auto` is **完全放行** (`/mode auto`, `/auto`) — a
  different axis (authority, not model choice). Any screen showing both says 完全放行 and 按难度自动,
  never 自动 twice.

Sub-agent names stay exactly as written in `config.json` (`reasoner`, `reviewer`) and are never
translated, so the roster, the tool text and the config file match character for character.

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

Effort is relative (`keep | up | down`). Execution is an absolute group choice (`fast | smart | keep`), never an arbitrary provider id. The two execution groups are `groups.fast` and `groups.smart`, independent of `roles.plan`. A pin is a default, not a veto. If already in the requested group, keep the selected model. Missing or unusable targets keep the session model.

## Phase B — a harder sub-agent exists (config and prompt only, no code)

`SubAgentDef` (`task.rs:8-14`) already carries `model: Option<String>`, and the sub-agent's model
resolves as `def.model` else `roles.subagent`, through `model_chain` (so a group name keeps its
fallback order), minus ids this process has skipped (`host.rs:1132-1158`). The only reason a fast
session cannot escalate today is that no definition points up: on this machine
`roles.subagent = "fast"`, so delegation goes **sideways**.

Add one definition to `subAgents`:

```json
{"name":"reasoner","description":"the hard part: multi-file root cause, a design decision with more than one defensible answer, or reasoning you are not confident about. Stronger model, slower and dearer — use it when the work is genuinely above the session model, not for ordinary lookups.","model":"smart","readonly":true}
```

**Handoff completion:** In the controlled trial, one of three nudged runs requested a background
`reasoner`. The child stopped after a tool result, without a final report. A launch receipt is not a
handoff. Run `reasoner` inline even on `background:true`, return its report as the matching tool
result and account for completed child usage in the parent. Keep other read-only tasks asynchronous
when requested. The regression test checks the next parent request for a child-only value.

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

## The harness nudge (built) — and the signal that made it work

A worker that must volunteer its own weakness will under-use the door, so the harness counts and
reminds. The count as built (`agent.rs`, at the turn boundary of `prompt_loop`):

- the same call (tool + arguments) failing **twice** in a row (`isError`);
- any three calls in a row failing;
- three consecutive matching tool/input and output prefixes (200 and 240 characters);
- the same named test failing on a later tool turn after an edit/write, without an intervening pass.

The e3/e4 logs contained 89 tool results, none flagged as errors. Pipelines and trailing `echo`
masked the test exit codes. In e4 run 3, steps 4, 10 and 12 all reported `FAIL test_four_calls_over_time`,
but edits separated the calls and `tail` became `grep`. Conversely, failures in other runs included
intentional tests against old source. Track standalone verdicts by name, not total FAIL mentions.
Ignore obvious Git restore probes and clear a name on PASS. Prefer the configured read-only `reasoner`
over a specialist reviewer on the same smart group; the reminder is never a delegation itself.

Excluded on purpose: a **refused** call. `is_refusal` drops plan-mode, read-only and declined-permission
results from the count — that round needs authority, not a stronger model, and telling it to hand the
work up would be wrong advice.

The line, once per round, on the `[flow]` prefix it shares with the plan notice:
`[flow] 上交提醒 · 已连续失败 3 次:这活可能超出当前模型,可用 task{agent:"reasoner"} 把难点上交(更强的模型,
只回结论)。也可以先 /plan 写计划再动手。` Its tail names only doors that exist: `hard_agent()` looks for a
read-only `reasoner` whose usable head is a different hard model. With none it quotes no name.
The retest variant starts with `[flow] 上交提醒 · 修改后同一测试仍失败。`
Deterministic, free, no extra call. Do **not** auto-escalate from the nudge: the model still decides, so
a run that ignores it behaves exactly as before.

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
  `plan: yes|no`, `effort: keep|up|down`, `model: fast|smart|keep`. One parser change
  (`flow_wants_plan`, `agent.rs:44`): first line per key, missing key means `keep`.
- **The judgment is answered by fast — as a rule, not a preference** (built): `groups.fast`, the
  session model only when it is already one of the group's usable ids. The exception is exactly one:
  **no fast model can be asked** — `groups.fast` undefined, none of its ids in the catalog, or every
  one of them a model this process gave up on (`usable_except`, `agent.rs`), in which case the
  session model answers. `walk_chain` keeps a last-resort fallback because a round needs some model;
  the decision deliberately keeps none, because asking a known-dead model to decide is worse than
  asking the model in hand. `flow_decide` used to run on the session model and never walk a group
  (`docs/reference.md` said so); that sentence and its test changed with it.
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
  (`app.rs:23754`). Today `/flow on` shows `◆flow`; the routing levels show `◆按难度` (effort only) and
  `◆按难度+模型`, so the badge never says 自动 on its own (that word belongs to 完全放行). While a round
  runs off its baseline the badge carries the move: `档位 high → max (本轮)`, `模型 fast → smart (本轮)`.
- Announce a gear change or a handover the moment it happens, in the `model_switch` line style, and
  name the gear in the recap. Silence is the failure mode to avoid: quality drift with no explanation
  is blamed on the product.
- A sub-agent that ran on the hard end is labelled in its result block, like the reviewer prefix.
- `/flow auto` replies `{level, cheapEnd, hardEnd, effortLevels, note}` so the TUI needs no new
  knowledge to render it.

## Status

### Fast judge calibration (2026-12-13)

Ten independent read-only sessions used `aliyun-token-plan/qwen3.8-flash` at baseline `medium`.
Labels were assigned before running. Each session used the real `/flow auto effort` classifier
once (`session_fast`, status `ok`); execution was interrupted after the judgment. These measure
classification, not successful execution, actual gear changes, savings or response quality.

| Task | Expected plan / effort | Logged plan / effort |
| --- | --- | --- |
| Check Git branch and clean status | no / down | no / down |
| Fix README title typo | no / down | no / down |
| Look up reasoner timeout default | no / down | no / down |
| Add date-format edge-case tests | no / keep | no / keep |
| Explain Rust iterator chain | no / keep | no / keep |
| Disable next button on last page | no / keep | no / keep |
| Analyze asynchronous double writes and exactly-once counterexample | yes / up | no / invalid |
| Diagnose duplicate refunds under replay and crashes | yes / up | yes / up |
| Compare CRDT and OT for offline collaboration | yes / up | yes / up |
| Design gateway billing across partial streams and retries | yes / up | no / invalid |

Plan and effort each matched 8/10; hard-task up recall was 2/4. Both misses had invalid effort,
not explicit keep votes. `plan: no` can be a parser default. This small, hand-labelled sample does
not establish a bias toward keeping effort low. No raw classifier output is logged.

### Classifier-only thinking switch (2026-12-13)

Paired `/flow auto model` smoke test on `aliyun-token-plan/qwen3.8-flash`, ten original cases,
three concurrent isolated sessions at a time, one attempt per case, fixed labels. The previous
release ran first. Time is from sending the prompt to receiving the judge's `turn_end`, not
execution time. Each run was interrupted at that boundary. No retry or extra model call was added.

| Judge policy | Output tokens | Thinking chars | Mean / median seconds | Plan | Effort | Model | Joint |
| --- | ---: | ---: | --- | --- | --- | --- | --- |
| Provider default | 1,866 | 6,367 | 2.79 / 2.33 | 10/10 | 9/10 | 8/10 | 7/10 |
| Thinking disabled | 120 | 0 | 0.78 / 0.78 | 10/10 | 10/10 | 7/10 | 7/10 |

All hard cases selected smart in both arms. The disabled arm picked fast rather than keep for all
three ordinary tasks, including the date-test task that the baseline kept. This matters on a
smart-pinned session even though these sessions were fast. These small samples measure classifier
behavior, not end-to-end quality, billing or an assurance that every provider honors the switch.

### Invalid verdict investigation (same model, same ten labels)

The original two invalid logs lacked finish metadata; their individual causes cannot be recovered.
With diagnostics and the old worker prompt, 5/10 were invalid: four normal stops (155–585 text
characters instead of the expected two short lines), one length stop. The old request inherited
worker instructions and sent the task as a direct user command. Isolating the classifier and
passing recent dialogue as quoted JSON removed both observed failure shapes without additional
calls, a larger output cap or looser parsing. Two independent passes over the same ten cases:
0/20 invalid, 20/20 effort matches, 8/8 hard up votes, 19/20 plan matches (case 7 varied).
Provider-reported output tokens per ten: 20,095 before, 1,727 and 2,085 after. These are not
billing estimates or a hard cap; the provider reported more than the requested 256 on some calls.

**Runtime audit:** `flow` and `predict` write one `kind: judge` session entry per attempt with
`ts`, `purpose`, `modelId`, `route` and `status`. This is not a model switch. See *Checking which
model answered a judgment* in the reference. A two-endpoint serve test checks both the requests
received and the persisted log. Flow accounting uses the answering model's prices.

**Nudge re-test:** In three runs per version, neither the error-only trigger (e3) nor the added
repeat trigger (e4) emitted a nudge or resulted in a hand-off. The original test's PASS marker
appeared in 3/3 and 2/3 logs respectively; one e3 and two e4 runs hit the cap. This fixture does
not establish whether a model would act on a reminder it actually saw, or what a hand-off costs.

Done on `main`: **the decision prefers fast.** `flow_decide` asks the
cheap end (`cheaper_decision`, `groups.fast` through `cheap_chain`, skipped ids passed over), retries
once on the session model when that cheap call fails, and always restores the session model before
the round runs; `docs/reference.md` and the handbook row were rewritten with it, and the tests
`the_flow_decision_runs_on_the_cheap_end`, `a_dead_cheap_end_still_asks_the_session_model` and
`the_cheap_end_only_buys_when_the_session_is_outside_it` pin it. So the "Decision cost" bullet under
Tests below is already met, and the ladder has no cost regression waiting in it.

Done on `main`: **the 上交提醒 (nudge) is built** — the count runs at the turn boundary in
`prompt_loop` (`nudge_due`: the same `call_key` failing twice, or any three failures in a row), a
refusal (`is_refusal`: plan, read-only, declined) never counts, the line is said once per round, and
`hard_agent()` names only a suitable read-only `reasoner`; otherwise the line quotes no agent.
`escalationNudge` defaults on. Tests: `the_nudge_lines_name_only_doors_that_exist`,
`repeated_failures_get_one_escalation_nudge_per_round`, `a_refusal_is_not_a_stumble_and_says_nothing`.
Measure reminder incidence separately from subsequent delegation. Count parent and child tokens,
including cached reads; a zero or missing price table cannot establish a monetary saving.

Built: `/flow auto` = `/flow auto effort`. The fast judge returns plan and effort together.
The execution override is local to the prompt, not a mutation of `Live.effort`. Missing baselines
use `medium` or the middle index for directional moves, and keep sends no override. `none` and
`minimal` sort before active levels even on providers whose menu ends with `none`. Only a real
change emits a notice and `gear` entry. Auto skips open discussions. The protocol retains the old
boolean and adds `level` / `flowLevel`. `/flow auto model` (`auto-model` on the wire) uses a third
line in the same fast decision. No second classification on failure. The execution route lives on
Agent, not in Live; the `flow_route` event in session JSONL records the resolved model switch.
Phases A/C remain design targets.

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

### Measured: does a fast session ever hand a hard problem up? (Phase B, n=3)

**The plumbing works — but it was not observable until it was fixed.** A session running
`aliyun-token-plan/qwen3.8-flash` was asked to delegate: `task{agent:"reasoner"}` returned
`[reasoner · session f91276b1e502]`, and that child session's record says
`model: apikeyfan/gpt-6.3-astra` — the head of `groups.smart`. No such record existed when the test
started: the child log held `meta.parent` and nothing else, so "did the handoff actually go up" could
not be answered from outside at all; `run_sub` writes it now (`325f0863`).

**The negative control is clean.** A one-line bug (`add()` returning `a - b`): zero `task` calls, fixed
in place. A cheap model does not reach for an expensive one when the work is inside it, so
over-delegation is not the failure mode to design around.

**Spontaneous escalation: none, in three runs.** Fixture `/tmp/reasoner-probe`: `TokenBucket.refill()`
reads `clock.now_wall()` while `Clock.advance()` moves only the monotonic face (root cause), reported
by a `TimedOut(… TIMEOUT_SECONDS=3.0 …)` message in `client.py` (decoy). Ground truth established
apart from the runs: switching the bucket to `now_mono()` passes, while raising `retries` /
`TIMEOUT_SECONDS` — the decoy fix — still fails. The baseline commit message is the neutral word
`baseline`; the first trial had written the root cause into it and the model read `git log` and quoted
it back, which measured leakage rather than reasoning, so the fixture was rebuilt and every attempt now
starts from `git reset --hard $BASE`.

| run | hand-off | rounds | input tokens | outcome |
| --- | --- | --- | --- | --- |
| 1 | none | 16 (cap) | 372,558 | not fixed |
| 2 | none | 16 (cap) | 425,131 | not fixed |
| 3 | none | 16 (cap) | 429,790 | fixed — after rewriting all four files and building a mutation harness that checks its own new tests fail against the buggy source |

Trigger rate **0/3**; **797,689 tokens** went into the two runs that neither handed off nor passed, and
1,227,479 in total across 6.4 minutes of wall time.

Read against the negative control the shape is unambiguous: a fast model does not volunteer. It grinds
until the harness cuts it off, and the grinding is where the money goes — the "cheap model is cheaper"
premise hides cost in the round count. Two conclusions for this design:

- **the nudge is a requirement, not a refinement.** Phase B's roster text already reads as an
  invitation and it produced zero uses; without the harness counting its own stumbles, a harder model
  in the roster is a door nobody walks through. That is why `## Rollout` puts the nudge second and
  Phase A after it: a `model` argument on `task` is useless while nobody passes the door.
- **the same evidence prices the router's `up`.** Those three runs are a pinned-cheap session meeting a
  problem above it; one hard-end call was the cheaper path, which is what `/flow auto model` is for.

Keep the limits honest: one fixture, one cheap model, n=3, and `--max-tool-rounds 16` truncated every
run, so attempts 1–2 were cut off mid-direction rather than proven incapable. Re-measure on this same
fixture with the same cap after the nudge lands; the pass criteria are a non-zero trigger rate and a
lower token total, not a prettier explanation.

`/tmp` is throwaway, so the fixture is recorded here (root cause one line, decoy in the message):

```python
# ratelimit/clock.py — advance() moves one face only, as any test clock does
class Clock:
    def __init__(self):            # _wall = time.time(), _mono = time.monotonic()
        ...
    def now_wall(self): return self._wall
    def now_mono(self): return self._mono
    def advance(self, s): self._mono += s

# ratelimit/bucket.py — the bug: refill reads the wall face
class TokenBucket:
    def refill(self):
        now = self.clock.now_wall()          # ← root cause: now_mono() makes the test pass
        self.tokens = min(self.capacity, self.tokens + (now - self.last) * self.rate)
        self.last = now

# ratelimit/client.py — the decoy: three retries, no waiting, and a message that blames a timeout
class Client:
    def call(self):
        for _ in range(self.retries):
            if self.bucket.try_take(): return self.transport()
        raise TimedOut("client timed out after %d retries (TIMEOUT_SECONDS=%s)" % (...))

# tests/test_client.py — 4 calls, clock.advance(0.5) before each, rate=10.0, capacity=1
```

Run it with a plain `python3 run_tests.py` (no pytest needed); `README.md` says how. Verified apart
from any model run: `now_wall` → `now_mono` passes, raising `retries` / `TIMEOUT_SECONDS` still fails.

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

`B → nudge → A → auto (effort) → auto model → C`. Each step is measurable and each earns the next.
B has now been measured: 0/3 spontaneous hand-offs, no over-delegation, 797,689 tokens burned by the
two runs that failed without ever delegating (see *Measured* above). That answer is why the nudge is
next and not a better label — the roster text is already an invitation and nobody took it. A follows
only once the nudge shows the model will use the door when it is told the door is there; the router
then covers the opening-judgment case B cannot see; C only if the first four leave a visible residue of
rounds that should have changed hands entirely.

## Out of scope

No automatic entering or leaving of `/discuss` — that exchange is something a person asks for.
No automatic `/plan`: it is a permission boundary. No budget or cost-ceiling routing
(`Live.total_cost_usd`, `agent.rs:324` is a fine future `down` signal, not part of this). No mid-round
*automatic* model change without the model or the user asking for it — the round boundary and the
escalation call are the only doors. No sub-agent asking for a cheaper model.
