# Swarm multi-team arbitration (spec030)

Implements the tiered conflict arbitration sketched in
[`docs/superpowers/specs/swarm/030-conflict-resolution.md`](superpowers/specs/swarm/030-conflict-resolution.md)
for disputes that span **more than one team** — the delegated children of a common ancestor Swarm.
The implementation lives in the dispute functions of `crates/tango-swarm/src/collab.rs`; the
end-to-end rules are pinned by `cargo test --locked -p tango-swarm --test arbitration`
(`crates/tango-swarm/tests/support/arbitration.rs`).

## Model

A dispute is a durable record (`recordType: "dispute"`) stored as a message row in the `arbitration`
group, correlated by `dispute:<disputeId>`. It is **owned by its anchor swarm** and never rewritten:
evidence appends bump `evidenceVersion`, new evidence after resolution reopens the record, and every
decision is appended to `decisions[]`.

| Field | Meaning |
| --- | --- |
| `swarmId` / `anchorSwarmId` | The anchor: the common ancestor whose subtree contains every party and every disputed task. For a single-team dispute this is the team's own swarm. |
| `parties` | Member ids that belong to the anchor swarm itself. |
| `partyRefs[]` | Delegated-child parties, each `{ref: "<swarmId>/<memberId>", swarmId, memberId, label}`. |
| `taskIds` / `blockedTasks[]` | The related work. Each blocked entry remembers `{taskId, swarmId, previousStatus, revokedLeases}`. |
| `claims[]` | Each side's `statement`, `authorMemberId` and `evidence[]` entries (`kind`, `reproducible`, optional `private`). |
| `negotiations[]` | Bounded L2 dialogue (`round`, `actorMemberId`, `position`). |
| `tier`, `status`, `requiresUser`, `decisions[]`, `evidenceVersion` | Arbitration state. |

## Anchoring a multi-team dispute

`dispute.open {swarmId, title, category?, parties?, partyRefs?, taskIds?, claims, maxNegotiationRounds?, blockTasks?}`

For work spread over delegated teams the dispute is opened **at the common ancestor**, and the
children join through `partyRefs`:

```jsonc
dispute.open {
  "swarmId": "sw-anchor",                       // the parent that delegated to both teams
  "partyRefs": ["sw-team-a/m-a1", "sw-team-b/m-b1"],
  "taskIds": ["task-a1"],                        // a task that lives inside sw-team-a
  "claims": [ /* ... */ ]
}
```

Validation is scoped, and it fails closed:

- each `partyRef` must be `"<swarmId>/<memberId>"` — otherwise `INVALID_REQUEST`;
- the referenced swarm must exist (`NOT_FOUND`) and be the anchor or a descendant of it
  (`CONFLICT: ... outside the anchor subtree`). A sibling team cannot be dragged in through a
  child as anchor, and a team from an unrelated lineage can never be joined;
- the member must belong to **the swarm named in the ref** (`NOT_FOUND: partyRef member ... not
  found in swarm ...`) — membership in the anchor is not enough, and duplicates across
  `parties`/`partyRefs` are rejected;
- claim authors, later `dispute.addEvidence` authors and L4 reviewers are validated against the
  anchor **subtree**, so a delegated worker can author a claim at the parent;
- every `taskId` must live in the anchor subtree (`CONFLICT`), otherwise the anchor could freeze
  unrelated lineages.

## Blocking and restoring the right swarm

Opening a dispute with `blockTasks: true` (default) revokes the active leases of the listed tasks,
marks them `blocked`, clears their assignment and returns the freed members to `idle`. Stale
writers keep failing on their old fencing token.

Only related work stops. Tasks in the *other* team, tasks owned by the anchor, and tasks in swarms
outside the dispute keep their assignments and leases — the arbitration never pauses an unaffected
team.

Because a multi-team dispute lists tasks from several swarms, each `blockedTasks[]` entry records
the **owning** `swarmId`, and restore uses it:

- the task row is looked up and updated with `WHERE id = ? AND swarm_id = <owning swarm>`;
- after the decision, `schedule_swarm` runs for every distinct owning swarm of the restored tasks
  (not for the anchor), so the child team re-dispatches its own work with a fresh lease and a
  higher fencing token;
- `task.blocked` / `task.unblocked` events carry both `swarmId` (the dispute's anchor, where the
  audit lives) and `taskSwarmId` (the team that owns the work).

## Tier rules

| Tier | Who decides | Requirements enforced in `dispute.decide` |
| --- | --- | --- |
| **L1 objective evidence** | evidence, not opinion | `chosenClaimId` required and must carry reproducible objective evidence (`contract_test`, `test_result`, `data`, `runtime_result`, `approved_constraint` with `reproducible: true`). **Contradictory objective claims are rejected**: if two claims each cite reproducible evidence, L1 cannot pick a side (`CONFLICT: contradictory reproducible objective claims; escalate beyond L1`) — conflicting evidence is escalated, never voted into a fact. |
| **L2 direct negotiation** | the parties | at least one `dispute.negotiate` round; rounds are bounded by `maxNegotiationRounds`. |
| **L3 common-ancestor Coordinator** | the anchor's coordinator | negotiation attempted; `decidedBy` must be a `role: "coordinator"` member **of the anchor swarm** (`CONFLICT: L3 decision must be issued by the coordinator of the anchor swarm ...`). A party, a child team's own coordinator or a free-text caller cannot self-decide. Reproducible evidence still binds the decision. |
| **L4 independent review** | a Reviewer/Evaluator outside the dispute | reviewer exists inside the anchor subtree and is not a party (in any team, `parties` **or** `partyRefs`), not the author of the chosen claim, and **not an implementer of any disputed task** — assignee, any historical lease holder in `task_leases`, or any `task_attempts` member (`CONFLICT: independent reviewer cannot have implemented a disputed task`). Reproducible evidence still binds the decision. |
| **L5 user** | the local user | mandatory whenever `requiresUser` is set: categories `scope`, `budget`, `permission`, `security`, `risk`. L1–L4 attempts fail with `CONFLICT: ... require user decision (L5)`, even when the caller is the anchor coordinator or an independent reviewer. |

`scope/permission/budget/security/risk` categories are marked `requiresUser: true` at open time, so
the dashboard, `dispute.list` and `dispute.get` all show which disputes are parked for the user.

## Negotiation is for related parties only

`dispute.negotiate {disputeId, actorMemberId, position}` accepts **only** a member listed in
`parties` or `partyRefs` (`FORBIDDEN: only disputing parties can negotiate this dispute`). Teams
negotiate directly across the lineage — a delegated child's member negotiates a dispute anchored at
the parent without exposing anything else about either team. Anyone else is denied, including
another member of a party's own swarm and the anchor's coordinator or reviewer; they act through
L3/L4 instead of speaking for a party.

## The reviewer view (redaction)

An independent reviewer must see the evidence, not the private context of the teams.
`dispute.get {disputeId, view: "reviewer"}` returns a redacted projection (`view: "full"`, the
default, is unchanged):

| Content | Reviewer view |
| --- | --- |
| member ids (`parties`, `partyRefs`, claim authors, `decidedBy`) | replaced by opaque labels `party-1…party-N` in party order; a claim author outside the party set becomes `external-author-K`; a historical decider becomes `"redacted"` |
| swarm ids (`swarmId`, `anchorSwarmId`, `blockedTasks[].swarmId`) | `null` — the reviewer learns the shape of the conflict, not which team is which |
| `negotiations[]` | withheld entirely (`negotiations: []`, `negotiationsRedacted: true`, `negotiationRounds: N`); the parties' dialogue stays private |
| evidence entries flagged `"private": true` | replaced by `{"redacted": true, "reason": "private"}` |
| identity fields inside evidence entries (`memberId`, `authorMemberId`, `collectedBy`) | nulled |
| reproducible evidence, statements, `taskIds`, category, tier, status, decision reasons, `evidenceVersion` | kept — this is what the reviewer must weigh |

Unknown `view` values are rejected with `INVALID_REQUEST`, so a caller can never ask for a
"partially redacted" mode by accident.

## Arbitration never elevates policy

Resolution only restores tasks and records the decision. It cannot widen authority:

- `dispute.decide` rejects any parameter that would grant scope — `allowedCapabilities`,
  `grantCapabilities`, `allowedDirs`, `grantDirs`, `allowedTools`, `grantTools`,
  `grantPermissions`, `policyElevation`, `elevatePolicy`, `elevatePermissions` — with
  `INVALID_REQUEST: arbitration cannot elevate policy: ... is not a dispute.decide parameter`;
- budget / scope / permission / security / risk disputes cannot be approved inside the swarm at all
  (L5 only), so neither the Coordinator's L3 nor a reviewer's L4 can lift a ceiling, a reservation
  or a permission;
- no dispute code path writes to `swarm_members` grants, delegation ceilings, budgets or approval
  records; member grants stay unchanged across a full arbitration cycle (asserted in the test via
  `member.grants`);
- reproducible objective evidence cannot be overridden by L3 or L4, and safety, quality and budget
  gates are outside the reach of any decision record.

## Audit trail

Every step is emitted as an event queryable through `audit.query` / `audit.export`:
`dispute.opened` (with `anchorSwarmId`, `parties`, `partyRefCount`, `blockedTaskIds`,
`requiresUser`), `dispute.negotiated`, `dispute.evidence_added`, `dispute.reopened`,
`dispute.resolved` (tier, decision, chosen claim, decider, reason, evidence version, restored tasks)
plus `task.blocked` / `task.unblocked` with `taskSwarmId`. New evidence after a decision appends a
reopened record and a fresh decision entry; prior decisions are never rewritten.

## Test map

`cargo test --locked -p tango-swarm --test arbitration`

- `tiered_dispute_arbitration_blocks_only_related_work_and_preserves_history` — the single-team
  baseline: evidence-backed L1, bounded L2, stale `evidenceVersion`, reopen-without-rewrite, L4
  party/self-review rejection, permission disputes needing L5, only-related-work blocking.
- `multi_team_arbitration_anchors_children_and_redacts_the_review` — spec030 multi-team coverage:
  scoped `partyRefs` validation (wrong member, outside subtree, wrong anchor, malformed ref),
  cross-team task blocking with restore and re-dispatch in the owning swarm while the sibling team
  and an unrelated lineage keep running, related-party-only negotiation (anchor reviewer and
  non-party teammate denied), reviewer-view redaction of identities/team references/dialogue/private
  evidence, contradictory objective claims refused at L1, L3 restricted to the anchor coordinator
  (and still bound by evidence), L4 refusing implementers/parties/out-of-subtree reviewers, and
  L5-only budget and scope disputes with no policy-elevation path.
