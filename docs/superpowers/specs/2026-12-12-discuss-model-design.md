# Temporary discussion models

A discussion borrows a model, not a new session. The first implementation request must use the route active immediately before this discussion, with the agreed conversation in context.

## Command and configuration

- `/discuss <model> <topic>` uses the explicit model ID or configured group. `/discuss <topic>` uses `discussModel` from the effective config (for example `{"discussModel":"smart"}`), otherwise the current route. Missing or blank means no override. Bare `/discuss` still prefills the command. `off` and `退出` remain reserved.
- With a nonempty topic following it, a known ID or group, a suggested group (`fast` or `smart`), or a provider/model-shaped first word is a selector. Unknown IDs are rejected and missing suggested groups show setup help. No fuzzy matching on other free text; otherwise keep the whole topic, including its first word. A lone token remains a topic. An invalid configured default or unresolvable selected group produces an actionable error, not a silent substitution.

## Lifecycle

Serve resolves the route with the existing model catalog and group-chain logic before accepting a discussion. The TUI waits for success before submitting the topic (without the selector); on failure retain the draft and do not send a normal prompt. Keep existing protocol clients that only send `on` working. A route change during a running turn takes effect at once, the same way `/model` already behaves; entering a discussion that is already open keeps the original return point.

On entry remember the active model ID, group/chain, fallback position and skip state, effort and permission mode. Activate the discussion route read-only without writing global model preferences. Ordinary follow-ups stay on that route. Re-entering with a different explicit selector may change the discussion route but never overwrite the original return point. Show the actual active model and discussion state in the TUI.

Use the harness's existing confirmation predicate. On confirmation restore the saved route and permissions **before** dispatching the execution brief. `/discuss off` restores without executing. No second session or summary handoff. If restoration fails, stay read-only and explain the missing route; never implement on the temporary model by accident.

Persist non-secret route identifiers and mode in the discussion log so resume/restart can reconstruct both routes even if the default changes. Older mode-only records keep their original behavior. Never persist provider credentials in these records.

## Status

Implemented on `main` (core helpers `discuss_split`, `discuss_pick_sel`, `discuss_route`, `discuss_back`; `discuss_route` on `Live`; the `discuss` command's `text`/`model`/`topic`; the TUI's wait-then-submit; the log's `route`/`discussModel`; `discussModel` in config docs).

## Acceptance

Cover explicit > configured > current, ordinary multi-word topics, invalid defaults, group fallback and pinned model restoration, repeated entry, restart, cancel and two consecutive discussions. Assert the model used for the first implementation call, not just the displayed name. Test TUI acknowledgement ordering, error recovery and status updates. Update the handbook and config/protocol reference with the feature.
