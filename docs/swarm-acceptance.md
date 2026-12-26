# Swarm acceptance evaluation

This note documents the acceptance-authority rules implemented by the Swarm runtime
(`acceptance.evaluate` and the `agent.call` action `acceptance_evaluate`). It is the
operational companion to design 016 (acceptance criteria) and 017 (quality assurance).

## Criterion fields

Each criterion stored on a Swarm may carry:

| Field | Meaning |
| --- | --- |
| `id` | Stable criterion id within the Swarm. |
| `text` | Verifiable expected outcome. |
| `required` | Required criteria must be `satisfied` before the Swarm can complete (default `true`). |
| `taskId` | Optional artifact/task link. A linked criterion is invalidated when that task gets a new deliverable or rework. |
| `requiresUserConfirmation` | When `true`, only an explicit trusted user confirmation may mark the criterion `satisfied`. |
| `verificationMethod`, `evidenceSource` | Optional metadata describing how evidence is produced. `evidenceSource: "user_confirmation"` (and equivalent spellings) sets `requiresUserConfirmation`. |

Criteria are normalized on `swarm.define`, `swarm.create` and `swarm.setGoal`; unknown
permission-like fields are still dropped, while the confirmation flag and verification
metadata are preserved. The evaluator also tolerates the aliases
`userConfirmationRequired`, `requiresUser`, `confirmationRequired`, `confirmation: "user"`,
`confirmedBy: "user"` and equivalent `verificationMethod`/`evidenceSource` values.

## Who may evaluate

- **Trusted direct user RPC** (`acceptance.evaluate` with `evaluatedBy: "user"` or omitted)
  remains authoritative. It can confirm user-only criteria and retains backward-compatible
  minimal evidence for older callers, except that an explicitly supplied stale artifact
  reference is still rejected.
- **Member evaluations** — all `agent.call` calls with action `acceptance_evaluate`, plus direct
  RPCs whose `evaluatedBy` names a member of the Swarm — require independent reviewer authority:
  - The member role/capabilities must grant review/evaluation authority (for example role
    `reviewer`/`evaluator`/`qa`/`auditor`, or a `review`/`evaluate`/`acceptance` capability).
    An `implementer`/`worker` member is rejected outright.
  - For a task-linked criterion, the evaluator must not be the task assignee, must never have
    attempted the task (`task_attempts`), and must not have submitted one of the task's
    deliverables.
  - For a global criterion (no `taskId`), the evaluator must not be assigned to, have attempted,
    or have delivered any task in the Swarm. An implementation member therefore cannot
    self-evaluate a global criterion through `agent.call`.
- Legacy direct RPC labels that do not resolve to a Swarm member (for example an external
  `"reviewer"` string in older tests) keep their previous behavior for compatibility.

Policy conflicts (missing reviewer authority, self-evaluation, stale artifact, user-only
confirmation) return `CONFLICT`; malformed or empty evidence returns `INVALID_REQUEST`.

## Evidence binding to the current artifact

For member/agent evaluations, non-pending statuses (`satisfied`, `failed`, `blocked`) require a
non-empty evidence object bound to the current artifact version:

- A task-linked criterion must reference that task's **latest** deliverable via
  `deliverableId` (or match its current `digest` / `refUri`). Referencing an older deliverable,
  an unknown deliverable, or another task's deliverable is rejected. When the task has a branch,
  citing the Swarm's `integrationBranch` is accepted only after that task's latest integration is
  `merged`.
- A global criterion must reference the latest deliverable of one of the Swarm's tasks
  (`deliverableId`, `digest` or `refUri`) or cite the Swarm's `integrationBranch` with no
  unmerged completed branchful tasks remaining.
- Empty `{}` evidence, missing artifact references, or generic notes without an artifact anchor
  are rejected for agent/member evaluations. Explicit stale references are also rejected for
  trusted user evaluations; user evaluations that omit artifact references remain accepted for
  compatibility.

Deliverables remain versioned by creation order per task; adding a new deliverable, failing or
releasing a task, rejecting a review, or sending an integration conflict to rework invalidates
linked non-pending criteria back to `pending` and clears current evidence (`acceptance.invalidated`
keeps the previous evidence in the audit event).

## User-only confirmation

When a criterion requires user confirmation:

- Any `satisfied` evaluation from an agent, reviewer or other member is rejected, even if the
  evidence claims `confirmedByUser: true`; such claims in member evidence are not trusted.
- Only the trusted direct user RPC (`acceptance.evaluate` with `evaluatedBy: "user"`/omitted) can
  satisfy it. A direct user call counts as explicit confirmation; evidence should still reference
  the current artifact when available.
- Members may still report `failed`/`blocked` progress on such criteria; only final satisfaction
  is reserved to the user.

## Audit behavior

Successful evaluations emit `acceptance.updated` with `evaluatedBy`, evidence and the
`requiresUserConfirmation` flag. Denied `agent.call` attempts are audited as `agent.denied` by the
runtime and do not mutate `acceptance_states`. A required criterion can only turn the Swarm
`completed` after every required criterion is legitimately `satisfied` together with the existing
task/delegation/integration completion gates.
