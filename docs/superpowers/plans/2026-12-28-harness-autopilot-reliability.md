# Harness Autopilot Reliability

## Goal

Ensure an active user goal cannot silently stop after an associated background failure, and ensure Harness-owned temporary background resources cannot remain as misleading orphaned `Running` work.

## Scope

- Goal supervisor: persist and expose recovery/blocked state, wake the serial worker after a goal-associated failure, bound repeated recovery, preserve `/goal off`, pause, budget and user-input boundaries, and avoid duplicate queued continuations.
- Resource supervisor: classify background work as `job`, `service`, `watcher`, or `persistent`; track Harness ownership and dependencies; auto-reap only owned temporary resources after dependency loss and idle grace; never infer ownership from PID/command; keep services visible but exclude them from running-work counts.
- TUI: separate work counts from resource counts and show resource kind/state.

## Implementation slices

1. Add failing core tests for goal failure wakeup, stale/duplicate wakeup, bounded repeated failures, restart recovery, and explicit blocked state.
2. Add failing process/resource tests for classification, dependency retention, idle grace, shared dependencies, persistent exemption, and external-process protection.
3. Implement core supervisor state and resource ownership APIs; connect process finish and serve tick paths.
4. Update Background Center protocol projections and TUI counts/display; capture a rendered screenshot.
5. Update README, reference and handbook; run focused tests, full workspace/TUI tests, docs-check and hook-guard.

## Safety invariants

- A goal is not completed from a model assertion alone; completion requires existing goal evidence/stop semantics.
- A failed background item is never silently marked handled by the supervisor.
- Recovery is bounded and transitions to an explicit blocked/paused state with a user-visible reason.
- Only resources registered by this Serve instance with a stable identity can be auto-stopped.
- Persistent resources and resources with live dependents are never auto-reaped.
- No process is killed by PID or command-string matching alone.
