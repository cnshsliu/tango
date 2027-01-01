# Swarm TUI: Needs your attention

Design for review · 2027-01-01 · interactive `tango-swarm-runtime tui` only.

## Opening experience

Open on **0 Needs your attention** across local Swarms. Keep `1` Swarms, `2` Tasks, `3` Approvals, `4` Activity, `n` new project and `h` Owner. Tab and reverse Tab cycle through all five views. Preserve noninteractive snapshots. This is navigation, not a scheduler or a new authorization layer.

Example (illustrative, not measured data):

```text
[0 Attention]  1 Swarms  2 Tasks  3 Approvals  4 Activity
Needs your attention · 2
> Approval   Store / Publish     One-time permission · Review scope
  Paused     Portal / Login      Attempts exhausted 3/3 · Inspect failure

Live · 2 active projects · Tasks: 3 running / 1 blocked / 7 done · ¥42.80
↑↓ select   Enter inspect   h Owner   r refresh   n new   q quit
```

Reserve the summary and key hints below the scrolling queue. At narrow widths keep the reason and action before the long title, sanitize control characters, and offer the full text in detail. With no actionable rows show “No decisions needed” above progress; with no projects show `n` to create. Loading, partial coverage and a disconnected Runtime are different states, never an empty success.

## Queue rules, highest priority first

| Current evidence | Action on Enter (read-only) |
| --- | --- |
| Pending approval | Focus that approval in `3`; show requester, scope, reason, impact and grant duration where supplied. Mark missing details unknown. |
| Runtime identifies an exhausted task or a pause requiring intervention | Inspect that task's attempts, failure evidence and deliverables in Owner. For a project-only pause show the reason and Runtime hint in project detail. Suppress a duplicate pause row for the same exhausted task. |
| Current active lease has an unresolved stall escalation | Inspect the associated task and latest progress. Suppress when progress has resumed or the lease has changed. |
| Delivery blocked on a human decision | Open Owner with finish preview, criterion and evidence. Show failed criteria needing follow-up or explicit user confirmation after execution and integration have settled. Do not ask the owner to replace an independent reviewer. |

Within a priority use oldest known request first, then stable IDs; unknown times sort last. Exclude completed/cancelled projects and resolved items. Ordinary dependencies, unstarted work, cooperative pauses in progress, automatic cooldowns and normal review belong outside the queue. A historical event, elapsed time alone or a pending criterion is not proof that the owner is needed. Report incomplete coverage if evidence cannot be checked.

## Progress and freshness

Count running and paused projects as active, with pauses identified separately. Count distinct tasks in those projects by current state: executing, blocked/paused/failed, completed; distinguish queued/review/other work from running. Count each task once regardless of attempts. Show cumulative CNY spend for those projects, excluding child spend already included by an active ancestor. Label incomplete totals; never present missing spend as zero or a zero budget as a hard stop. This is not a historical success rate.

Use the existing background RPC worker and snapshot invalidation. `swarm.list` supplies project state, parent IDs and spend; `approval.list` supports a global read. Fetch `swarm.get` for active projects and `swarm.finishPreview` when delivery is a candidate. Use `task.get` for current lease evidence on escalation or inspection. Cache by full IDs, not titles. Invalidate on relevant changes; periodically reconcile even after missed events or reconnect. Bound detail reads per cycle, rotate through projects fairly, and prioritize input over background reads. Do not scan every project's history on each repaint. Show last successful refresh and coverage; on failure label stale data, disable decisions on it, and offer refresh. Never replay a write on reconnect.

## Safe interaction

- `↑↓`/`j`/`k` move the cursor. `Enter` rechecks project and target IDs before opening detail. `0` returns to the queue; Esc closes a modal before navigating. Keep the selection by `(swarmId, kind, targetId)` across reorder. If it vanishes, explain that it changed; require a new selection before acting.
- Enter, refresh and selection never mutate. Keep approval `a`/`d` then `y` and Owner preview then F2. Show the target and consequences before confirming. Invalidate a pending decision if its target, scope or status changes. Do not silently substitute another row or retry, resume, approve, take over or accept a result.
- After an action, refresh and show its outcome. Only current Runtime state removes a blocker. Distinguish a failed request from an unknown outcome after disconnect. Do not equate `readyToDeliver` with release or completion.

## Acceptance for implementation

1. Unit-test ordering, deduplication, stalled-lease recovery, normal review suppression, nested spend, missing fields and terminal projects. Exercise reorder, removal, stale confirmations, narrow terminals and a queue taller than the screen.
2. In an isolated Runtime with two projects, put a pending approval in the nonselected one. Start the interactive TUI, inspect the exact target, cancel without a write, confirm once, and verify the Runtime event and updated queue. Resolve another item externally while selected and verify no other target receives the action.
3. Exercise disconnection/reconnect, partial reads and a burst of routine events. Verify input remains responsive, no mutation is replayed, and the summary recovers. Capture terminal screenshots of populated, empty and stale states. Update handbook and reference with the keys and confirmation rules.
4. Compare against the current workflow: from startup one Enter reaches the highest-priority detail; no project search or typed Owner command is required to inspect it. Record false alerts and missed actionable items against Runtime state, not number of alerts shown.

Not included: changes to the regular Tango chat TUI, 3D HQ, creation wizard, Runtime policy, notification channels or historical analytics.
