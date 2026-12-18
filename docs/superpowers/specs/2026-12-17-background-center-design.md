# Background Center design

## Goal

Make background work visible and actionable without requiring another prompt, and let the model continue from a completed task at a safe boundary. Replace the current fragmented experience with one Background Center covering shell background processes, `/bg`, `/subagent`, and `task` sub-agents.

This is a coordination and presentation redesign, not a new scheduler. Existing execution, process isolation, worktrees, sessions, logs, and permission rules remain in force.

## Current problems

- `bash background: true` is visible to the model through `process_list`, `process_logs`, and `process_stop`, but has no user-facing slash command or persistent UI.
- `/tasks` lists `/bg` and `/subagent`, not those shell processes or all `task` workers.
- Completed shell processes are announced to the model only when a later prompt arrives. The task has already ended, but neither the UI nor the model reacts at that moment.
- History is split between `~/.tango/bg-results/<cwd-hash>.jsonl`, `~/.tango/tasks-bg.json`, and individual sessions. `tango bg` and `/tasks` each expose only part of it.
- A running task has no persistent screen presence. There is no place to see several tasks at once and open one.

## Non-goals

- No dependency graph, priority queue, automatic retries, or new cron/scheduler implementation.
- No change to process-group isolation, the eight-process limit for shell background processes, worktree lifetime, or permission modes.
- No automatic merging of a task's worktree and no privileged autonomous execution.
- Scheduled tasks created by `schedule_create` remain managed by `schedule_list`/`schedule_create`/`schedule_remove`; they are outside the first version's execution view.
- Existing `process_*` tools, `/bg`, `/subagent`, `/stop`, and `tango bg` remain compatible.

## Terms and identity

A **work item** is one unit shown by the Background Center:

| Kind | Source | Stable identity |
|---|---|---|
| `process` | `bash background: true` | `process:<pid>:<startedAt>`; `pN` is only the current serve's display id |
| `bg` | `/bg` | `task:<registry id>` |
| `subagent` | `/subagent` | `task:<registry id>` |
| `task` | `task` tool worker | `worker:<parent session>:<taskId>` |

Every item has: stable `uid`, display `id`, `kind`, `title`, `command` or `prompt`, `cwd`, `status`, `startedAt`, optional `endedAt`, optional `pid`, optional `sessionId`, optional `worktree`, a log/session reference, `unread`, and an `onComplete` policy.

Statuses are `running`, `done`, `failed`, `stopped`, and `unknown`. `unknown` is used only when persisted data cannot establish a final state; it is never presented as running. A process id reused by a new serve is a new item because its `uid` includes pid and start time.

## Architecture

### 1. Existing authorities stay authoritative

- `processes.rs` remains the live authority for shell background processes.
- `bgtask.rs` and `tasks-bg.json` remain the authority for `/bg` and `/subagent` execution and worktrees.
- `host.rs`'s `task` runner remains the authority for in-process workers.
- `bgresults.rs` remains the persisted record of ended shell processes and their output tail.
- Individual sessions remain the full transcript for `/bg`, `/subagent`, and `task` workers.

A new `background` core module assembles `BgWorkItem`s from these authorities. It does not copy or rewrite their logs and does not migrate existing sessions.

A small new state file, `~/.tango/background-state.json`, stores only UI/model coordination that existing stores cannot represent:

- `unread` per stable uid;
- `handledAt` per completion event, so a result is reconciled once;
- `onComplete` when explicitly supplied;
- schema version.

Writes are owner-only and atomic. A corrupt or unavailable state file must not stop execution: items still appear, events may be delivered again, and the UI says that read/receipt state could not be saved. No credentials are written to this file.

### 2. One event stream

The core emits `BackgroundEvent`s for `started`, `finished`, and `updated`. A finished event carries final status, timestamps, result summary, and a reference to the full output/session, not an unbounded log.

Serve translates these into `background` frames:

```json
{
  "type": "background",
  "event": "finished",
  "item": {"uid": "process:123:…", "id": "p8", "kind": "process", "status": "done", "unread": true},
  "pendingReconcile": true
}
```

A `background_list` command returns the assembled running and historical items plus running/unread counts. `background_show <uid>` returns the item and its full available log/session references. `background_mark_read` accepts one uid or `all`. `background_stop` routes to the existing process/task stop operation. `/tasks` and `/stop` use the same read model; old command results used by other clients remain supported.

`background_reconcile` is the model-channel command. Serve emits events and tracks pending receipts but does not autonomously start a model call while a client may be editing. The TUI sends `background_reconcile` only at a safe boundary (idle, empty input, no permission/picker/modal/manager, and no running turn). Serve validates that the batch is still unhandled, records it as harness context, and runs one bounded turn. If a user prompt wins the race, the command declines to start a second turn and the same batch rides that prompt instead. Receipts become handled only when the outcome is recorded, so a rejected or interrupted command remains pending and already handled results are not injected again.

The TUI subscribes to frames after `hello` and keeps a local `BTreeMap<uid, BgWorkItem>`. Startup reconciliation inserts any missing finished records without announcing old history as new. Duplicate events are idempotent by uid + status + endedAt.

### 3. Two deliberately separate channels

**UI channel — immediate.** Start/finish events update the badge and panel on the next draw and append one concise completion notice to the chat. No user prompt is required. A completion never waits for the model channel.

**Model channel — safe boundary.** Only items whose policy is `continue` can trigger a model reconciliation. Events are persisted as pending before any model call, so a shutdown cannot silently lose them. During a running turn they do not interrupt; they are offered when that turn ends. While the user is typing, answering a permission request, using a picker, or viewing a modal/manager, they remain pending.

The model receives one batch containing all unhandled `continue` completions, with the same information as the UI plus how to open full logs. This is logged as a background event, displayed as a muted system notice rather than a fake user bubble, and projected to the model as harness context. A reconciliation uses the current model, permission mode, round cap, budget, and abort flag. It does not elevate permissions.

The model may reply briefly, request more log detail, or continue with tools. A final response of exactly `…` suppresses an otherwise empty chat response. The UI shows that a background reconciliation is running so its model spend is not hidden.

## Completion policy

`onComplete` is `notify` or `continue`.

- `notify`: update UI and history only; no automatic model turn.
- `continue`: update UI immediately and offer the result to the model at the next safe boundary.

Defaults:

- `bash background: true`: `continue`, because these are usually model-started watches whose result determines the next step. The tool accepts an explicit `onComplete: "notify"` for dev servers and other long-running processes.
- `/bg`: `notify`; it owns an independent session and should not silently consume the parent session's model budget. An explicit subscription can opt into `continue` later without changing the default.
- `/subagent` and `task`: `notify`; their existing result delivery remains the model's notification path and must not be duplicated.

After a safe-boundary check, one automatic reconciliation handles the entire pending batch. New events arriving during it form the next batch; no new event means no new turn. Restart/resume shows unread history but never starts an automatic turn before the user's first prompt. If automatic reconciliation is not safe then, pending results ride the next prompt using the existing background-results context path.

## TUI design

### Badge

The input rule's right end places `BG` immediately before the existing `下一步`/`next` label (and before the busy tip when that is shown instead):

```text
─ BG 2 · 下一步 ─
─ BG ✓1 · 下一步 ─
```

- Running items: `BG N`; an unread marker may accompany it, but the running count remains primary.
- No running items but unread completions: `BG ✓N`.
- No running and no unread items: no BG label and no empty placeholder.
- The badge is bold accent text (`Tone::Button`), never a white filled button. It is visible busy or idle and has a clickable rect like the existing rule labels.

### Panel

Clicking BG (or `/tasks`) opens the Background Center in the existing manager surface at the top of the input box, not a scrim or floating modal. Its rule reads `后台 (N)` and carries the manager keys; Esc returns to the previous rule. Permission requests, pickers, and pending choices retain their existing precedence.

Rows are grouped as **Running**, **Unread finished**, and **History**, with running first and newest activity next. Running items are shown regardless of directory; history defaults to the current working directory, with a directory toggle for all directories. A row shows status glyph, display id/kind, title, elapsed or final state, and unread marker. Actions appropriate to the row are text buttons:

- `日志`: full available output in the read-only Viewer;
- `会话`: `/resume` the item's session where one exists;
- `停止`: running process/task only, through the existing stop path;
- `已读`: clear one or all unread markers;
- `worktree`: show the task worktree path where one exists.

`↑↓` selects, Enter opens the log, `s` stops, `r` marks read, `a` marks all read, `f` cycles all/running/failed filters, `d` toggles current/all directories, Esc closes. A missing session or log is shown as unavailable, not as an empty successful result. Deleting files or clearing history is outside this version.

### Screenshots and interaction acceptance

Add screen assertions for badge visibility, running/unread/history grouping, click rects, keyboard actions, and manager precedence. Also write PNG captures from the rendered test screen (adding a small test-only buffer-to-PNG helper if necessary) for empty, running, unread, and history states, and include their paths in the implementation result as required for UI changes.

## History and restart behavior

The panel is a unified read view, not a fourth history database. `bg-results` continues to retain the last 200 process results per directory and the last 40 output lines per result; `tasks-bg.json` continues to hold task status and session relationships. The panel can show all stored recent items and filter them without changing those retention policies.

After restart:

- persisted running entries are checked against the live authority before being labelled running;
- no pid reuse or stale registry row can create a phantom live task;
- completed/unread items remain available;
- old results are not announced as newly completed;
- unhandled `continue` results are delivered with the next user prompt, not an unsolicited startup turn.

`tango bg` keeps its current shell-facing output and `--cwd`, `--all`, and `--format json` behavior. `/tasks` becomes another door to the same panel rather than a separate task viewer. Existing model tools keep their process-specific meaning.

## Error handling

- Duplicate finish events update idempotently and never cause two reconciliations.
- Missing logs/sessions/worktrees disable only the corresponding action.
- State-file write failure leaves execution untouched and reports that unread/receipt state may be re-delivered.
- A stopped process is not a failure by itself; its status is `stopped`.
- A failed reconciliation is logged and can be retried by the next user prompt; it does not loop automatically.
- No completion can interrupt a model request, steal a permission prompt, or bypass the current permission mode.
- Log display and event payloads use the existing secret redaction path.

## Testing

Core unit tests cover stable identities, assembly from all sources, deduplication, status mapping, restart reconciliation, unread persistence, policy defaults, and corrupted state recovery.

Serve end-to-end tests use real short-lived background processes and fake models to prove: immediate finished frames, batch delivery, no mid-turn interruption, one reconciliation per completion, no repeat after restart, `notify` never starts a turn, `continue` starts at most one safe turn, and a busy/typing/modal client defers safely. Tests isolate `TANGO_HOME` and unset `TANGO_RESUME`.

TUI tests cover all badge states, panel rows and buttons, log/session/stop/read actions, filtering, and precedence over other managers. Tests include the PNG captures above. Core/client/guard tests, the separate TUI suite, docs-check, and hook-guard all run on Unix and Windows CI.

## Rollout

1. **Unified read model and UI:** assemble items, add `background_list`/`background_show`, BG badge, panel, actions, and history; move `/tasks` to this view without changing execution semantics.
2. **Live completion events:** add `background` frames, immediate badge/notice updates, unread persistence, and `background_mark_read`; keep next-prompt delivery as fallback.
3. **Safe model continuation:** add `onComplete`, `background_reconcile`, batching, safe-boundary checks, and the no-loop/no-startup-turn rules.
4. **Compatibility and docs:** retain `/bg`, `/subagent`, `/stop`, `tango bg`, and `process_*`; document the unified model, protocol frames, UI, policies, and history behavior in `docs/reference.md` and `docs/handbook.md`.

Each phase is independently testable and shippable; later phases do not require rewriting earlier ones.

## Acceptance criteria

- Starting two background tasks shows `BG 2` without another prompt; clicking it shows both and each can be opened/stopped.
- When one finishes, the UI updates immediately and its result is available even if the other is still running.
- With no running and no unread items, the badge is absent.
- A `continue` completion while idle and safe produces exactly one bounded model reconciliation; while busy or typing it produces none until safe.
- A `notify` completion never starts a model turn.
- Restart preserves history and pending results without phantom running tasks or automatic startup turns.
- `/tasks` shows shell background processes as well as `/bg` and `/subagent`; `tango bg` remains usable.
- Documentation, tests, and the required UI screenshots land with each user-visible phase.
