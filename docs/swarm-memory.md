# Swarm five-layer evidence memory

This note documents the memory subsystem implemented by
`crates/tango-swarm/src/memory.rs` (schema: `crates/tango-swarm/migrations/016_memory.sql`).
It is the operational companion to design
[2026-12-23-swarm-design.md](superpowers/specs/2026-12-23-swarm-design.md) §7 "Memory architecture"
(lines 73–105) and is part of the Phase 2 "five-layer evidence memory" roadmap item
([040 · Roadmap](superpowers/specs/swarm/040-roadmap.md)).

## Trust boundary

`memory.*` is a **trusted local operator RPC** surface, reached only through the Runtime's
authenticated local IPC (the same trust level as `swarm.create`, `acceptance.evaluate`, `team.*`).

* Agents have **no direct memory access**. The methods are not part of the `agent.call` action
  whitelist, and as a defence-in-depth check `memory::handle` rejects any argument envelope that
  looks like an agent call (`memberSessionToken`, or a top-level `action` key) with
  `FORBIDDEN` before it touches the database.
* Every mutation runs inside the caller's Engine transaction (`BEGIN IMMEDIATE`) and returns the
  events that must commit with it, so a rejected write leaves neither rows nor events
  (design 020 · persistence).
* Audit events never contain the entry body — only ids, the SHA-256 body digest, layer, key,
  version and status.

## The five layers

| Layer | Scope columns (`memory_entries`) | Meaning |
| --- | --- | --- |
| `agent` | `swarm_id` + `member_id` | Private memory of one member inside one Swarm. Never visible to another member's `memory.context`. |
| `task` | `swarm_id` + `task_id` | Knowledge tied to one task (decisions, findings, failed approaches). |
| `swarm` | `swarm_id` | Shared Swarm memory — the blackboard other members can be served from. |
| `project` | `project_digest` | Long-term project memory, isolated per project. `project_digest = sha256(normalized project_root)`, the raw path is never stored. |
| `global` | *(none)* | De-identified cross-project experience. |

The layer determines which scope columns may be set; the schema enforces the combination with a
`CHECK` constraint, so a `project` row can never carry a `swarm_id` and a `global` row can never
carry any project-identifying scope.

Entry identity is `(scope_key, key, version)` where `scope_key` folds the layer and its scope ids
(e.g. `task:s1:t1`, `project:<64hex>`). `version` increases on every correction; exactly one row
per `(scope_key, key)` is current (not `superseded`, not terminal).

## Lifecycle

```text
discover -> hypothesis -> verify -> confirm -> promote -> revalidate
                       |                                   |
                       +-> reject                          +-> update / expire
```

| Status | Meaning | Terminal? |
| --- | --- | --- |
| `discovered` | Raw capture, nothing checked yet. | no |
| `hypothesis` | An unverified conclusion. **Unverified conclusions stay hypotheses** — capture can only produce `discovered` or `hypothesis`. | no |
| `verified` | At least one sufficient evidence item currently verifies against the content-addressed store. | no |
| `confirmed` | Additionally confirmed by *independent* evidence (different `origin` from `created_by`). | no |
| `promoted` | The copy that now lives in the next broader layer. | no |
| `stale` | Was verified/confirmed/promoted; a dependency died, or revalidation came due. Restored by `memory.revalidate`. | no |
| `expired` | `expires_at_ms` passed (explicitly or by sweep). `prior_status` remembers what to restore. | yes |
| `rejected` | Refuted hypothesis. Row and evidence are **retained** for later inspection (design: failed approaches keep their evidence). | yes |
| `revoked` | Withdrawn by the operator (correct/withdraw path). | yes |
| `superseded` | Replaced by a higher version; `superseded_by` points at it. | yes |

Confidence is metadata in `0.0..=1.0` with status floors: capture default `0.3`
(`hypothesis` `0.4`), `verify` ≥ `0.75`, `confirm` ≥ `0.9`, promoted copy ≥ `0.75`.

## Evidence and the CAS rule

Evidence rows (`memory_evidence`) attach to an entry:
`kind` ∈ `deliverable`, `object`, `test`, `code`, `document`, `review`, `experiment`,
`user_confirmation`, `event`, plus `digest`, `deliverableId`, `eventSeq`, `uri`, `note`,
`origin`.

Evidence is *verified* only while the content-addressed store still proves it: the digest must be
registered in `objects` **and** the stored bytes must still hash to it
(`ObjectStore::read_verified`). `deliverableId` resolves to the deliverable's own digest, and a
mismatching explicit digest is rejected (`CONFLICT`). `eventSeq` must reference an existing event.

That check is re-run at every step that needs it — `verify`, `confirm`, `promote`, `revalidate` —
not only when the evidence is attached. **Promotion therefore only accepts verified, CAS-backed
evidence**: if the object bytes disappear after verification, the entry can no longer move to a
broader layer, and `revalidate` fails instead of silently passing.

## Promotion

`memory.promote` copies an entry one step broader and never narrows:

`agent -> task -> swarm -> project -> global`

* Source must be `verified`, `confirmed` or `promoted`, and must still carry verified CAS evidence.
* Target scope is resolved from the source: `task`/`swarm` stay inside the source Swarm (`taskId`
  is required for a `task` target), `project` derives its digest from the source Swarm's
  `project_root` (an explicit `projectDigest` must match — one project cannot write into another),
  `global` is unscoped. `agent` is never a promotion target.
* Promoting into a scope where the same `key` already lives with the same body is a no-op that
  returns the existing entry with `deduplicated: true`; a different body supersedes the old target
  entry (and marks its dependents stale).
* The promoted row copies the body, digest, tags/audience and evidence, and records provenance:
  `sourceEntryId`, `sourceVersion`, `sourceLayer`, `sourceDigest`, `promotedAtMs`.

**Global layers need de-identification.** `memory.capture` into `global`, and any promotion into
`global`, require an explicit `deidentified: true` and are screened against the Runtime's own
data: any registered `swarms.project_root` string, any `secret_refs` name or variable, and any
member id or name found in the title/body fails with
`CONFLICT` and `details.issues = ["project_path" | "secret_reference" | "member_identity"]`.
The rejected content is never echoed back into the error or the event log.

## Dependencies, invalidation and revalidation

Dependencies are explicit edges in `memory_dependencies` (`memory.depend`, or `dependencies` on
`capture`/`edit`). Cycles are rejected (`CONFLICT`), self-dependency is rejected.

When an entry is `rejected`, `revoked`, `expired` (explicitly or by sweep), `deleted`, or
`superseded` by an edit, every transitive dependent that was `verified`/`confirmed`/`promoted`
becomes `stale` with `prior_status` remembered and a `memory.stale` event naming the `dueTo` entry
and the `reason`. Entries below the verification threshold are untouched — there is no verified
claim to invalidate. The cascade is bounded by `MAX_CASCADE_STALE` (200 events).

`memory.revalidate` restores a `stale`/`expired` entry to its `prior_status` only when its CAS
evidence still verifies **and** no declared dependency is terminal, superseded or stale; otherwise
it returns `CONFLICT` naming the dead dependencies. Each success bumps `revalidation_count` and
`last_revalidated_at_ms`.

## Expiry

`expiresAtMs` and `revalidateAfterMs` are optional per entry (inherited on promotion unless
overridden). `memory::sweep_due(tx, now, &mut events)` — called from the Engine sweep tick — expires
due entries, cascades staleness, and marks revalidation-due entries `stale`; it processes at most
`MAX_SWEEP_EVENTS` (200) rows per call, oldest first. `memory.expire` performs the same transition
for one entry on operator request.

## Relevance-based context delivery

`memory.context {swarmId, memberId?, taskId?, limit?}` serves only what the caller is affected by:

* own `agent` entries (never another member's),
* `task` entries of the requested task,
* `swarm` entries whose `audience` is empty or names the requested task/member
  (`audience_json` is the relevance index; empty means the whole Swarm),
* `project` entries of the Swarm's own project, and `global` entries,
* live plus `stale` rows (flagged `needsRevalidation: true`); terminal rows are never served.

Results sort risk/interface-change knowledge first, then by confidence and recency, so interface
changes and risks reach affected members before unrelated material, and unrelated members are not
flooded.

## RPC methods

All methods take a JSON object and are dispatched through
`memory::handle(tx, root, method, args, now) -> Result<(Value, Vec<NewEvent>), RpcError>`.

### Reads

| Method | Arguments | Result |
| --- | --- | --- |
| `memory.get` | `memoryId`, or `layer` + `key` (+ scope ids, optional `version`) | Full entry: fields, `evidence[]`, `dependencies[]`, `dependents[]`. |
| `memory.list` | at least one of `layer` / `swarmId` / `projectDigest`; optional `memberId`, `taskId`, `status`, `keyPrefix`, `tag`, `includeSuperseded`, `limit` (≤200, default 50), `offset` | `{entries, total}`, newest update first. A scope is mandatory: there is no unscoped dump. |
| `memory.context` | `swarmId`, optional `memberId`, `taskId`, `limit` (≤100, default 20) | Relevance-filtered entries as described above. |
| `memory.history` | `layer` + `key` (+ scope ids), optional `limit`, `offset` | Every version of the key, newest first. |

### Writes

| Method | Arguments | Errors |
| --- | --- | --- |
| `memory.capture` | `layer`, `key`, `title`, `body`, optional `kind`, `status` (`discovered`/`hypothesis`), `confidence`, `tags`, `audience`, `source`, `evidence[]`, `dependencies[]`, `expiresAtMs`, `revalidateAfterMs`, `createdBy`, `deidentified` (required for `global`) | `INVALID_REQUEST` bad scope/limits/attestation, `NOT_FOUND` unknown swarm/member/task, `CONFLICT` de-identification issues |
| `memory.verify` | `memoryId`, optional `evidence[]`, `updatedBy` | `CONFLICT` when no CAS-backed evidence remains, or the entry is `stale` (use revalidate) |
| `memory.confirm` | `memoryId`, optional `evidence[]`, `updatedBy` | `CONFLICT` unless independent verified evidence exists; requires `verified` first |
| `memory.promote` | `memoryId`, `targetLayer`, optional `targetKey`, `taskId`, `projectDigest`, `audience`, `tags`, `expiresAtMs`, `revalidateAfterMs`, `deidentified` | `CONFLICT` non-adjacent target, missing CAS proof, wrong project digest, de-identification; `INVALID_REQUEST` missing target scope |
| `memory.reject` | `memoryId`, `reason` | `CONFLICT` from a terminal/promoted state |
| `memory.revoke` | `memoryId`, `reason` | `CONFLICT` when already terminal |
| `memory.expire` | `memoryId`, optional `updatedBy` | `CONFLICT` when already terminal |
| `memory.revalidate` | `memoryId`, optional `updatedBy` | `CONFLICT` when proof or dependencies no longer hold |
| `memory.edit` | `memoryId`, optional `title`, `body`, `kind`, `tags`, `audience`, `evidence[]`, `dependencies[]`, `expiresAtMs`, `revalidateAfterMs`, `updatedBy` | `CONFLICT` on terminal/superseded rows; creates `version + 1` and supersedes the old row |
| `memory.delete` | `memoryId` | Removes the row (evidence/edges by cascade) after marking dependents stale; the audit event keeps the digest |
| `memory.depend` | `memoryId`, `dependsOnId`, optional `remove` | `INVALID_REQUEST` self-dependency; `CONFLICT` on a cycle |

`memory.edit` is the correction path the design requires for project memory ("can be corrected,
revoked and revalidated"); `memory.delete` is the user's inspect/edit/delete control over promoted
knowledge. Both keep the superseded/deleted rows reachable through the event log.

## Events

`memory.captured`, `memory.verified`, `memory.confirmed`, `memory.promoted`, `memory.updated`,
`memory.revalidated`, `memory.rejected`, `memory.revoked`, `memory.expired`, `memory.stale`,
`memory.deleted`, `memory.dependency_added`. Each carries `memoryId` (plus `layer`, `key`,
`version`, status/digest fields) and is indexed by `swarm_id`/`task_id` when the entry has them, so
`audit.query` and the dashboard timeline show knowledge changes next to the work that caused them.

## Storage

| Table | Purpose |
| --- | --- |
| `memory_entries` | One row per version of a scoped key: lifecycle, confidence, scope, provenance, expiry/revalidation metadata. |
| `memory_evidence` | Artifact bindings; `verified` records the CAS check made when the evidence was attached and is re-checked on use. |
| `memory_dependencies` | Directed `entry_id -> depends_on_id` edges used for invalidation cascades. |

Indexes cover scope lookups (`memory_by_scope`), per-Swarm and per-project reads
(`memory_by_swarm`, `memory_by_project`), the sweep scans (`memory_expires`, `memory_revalidate_due`)
and the supersession chain (`memory_by_superseded`). Bodies stay in SQLite (they are small,
structured statements); large artifacts stay in the CAS object store and are referenced by digest,
never copied into the entry.

## Wiring (owned by the integration slice)

* `crates/tango-swarm/src/lib.rs`: add `pub mod memory;`.
* `crates/tango-swarm/src/store/migrations.rs`: register
  `Migration { version: 16, name: "016_memory", sql: include_str!("../../migrations/016_memory.sql") }`
  so `SCHEMA_VERSION_LATEST` becomes 16 (version 15 is already taken by `015_general_work.sql`,
  which is why this migration is numbered 016).
* `crates/tango-swarm/src/engine.rs`: route `memory.*` through the write transaction helper so
  `memory::handle(tx, &root, method, params, now)` runs inside `write_tx_with_events` (reads may
  reuse the same path), and add the post-commit `broadcast`. Do **not** add any `memory.*` action to
  the `agent.call` whitelist.
* Call `memory::sweep_due(tx, now, &mut events)` from the Engine's periodic sweep alongside
  `collab::sweep_expired_leases`.

## Not implemented yet

Automatic promotion driven by Runtime-observed evidence (today the operator/Coordinator triggers
`memory.promote`, and the Runtime enforces the rules), learned confidence models, embedding/semantic
ranking for `memory.context` (relevance is scope/audience based), cross-Swarm memory federation,
and retention/pruning policies for superseded rows. Design 028's team-profile optimization consumes
retrospectives, not this table, and remains separate.
