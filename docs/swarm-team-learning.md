# Swarm Team Learning: Evidence-Driven Profiles

This document describes how the Swarm Runtime turns completed Swarm runs into
structured retrospectives, and how repeated runs can drive *very conservative*
automatic improvements to a long-term team profile without ever mutating
permission grants, budgets, quality requirements, or the profile of a currently
running Swarm.

It implements the design recorded in
[028 · 长期团队复盘与证据驱动优化](docs/superpowers/specs/swarm/028-team-learning.md).

## What gets produced automatically

Every Swarm that finishes is archived in `<root>/archives/<swarmId>.json` and a
matching retrospective is written to `<root>/retrospectives/<swarmId>.json`.
The retrospective contains only factual, review-safe data:

* outcome state, duration, acceptance counts, task counts, rework, attempts,
  first-pass rate
* CNY spend and cost by kind
* per-member raw contribution counts (never a ranking)
* per-role, per-model attempt/completion statistics
* deliverable evidence references (digests, not paths or payloads)
* `roleComparability`: the task capability-shape signatures each role attempted
* evidence-sufficiency and confidence labels

Raw message payloads, credentials, directory/tool grants and unhashed project
paths are excluded. Project isolation is carried by `projectScopeHash`, not by
the raw path.

## Evidence rules for using a run

A retrospective is *only* allowed to influence a team profile when all of the
following are true:

1. **Same team and project scope** — `teamId` and `projectScopeHash` match the
   team profile.
2. **Evidence sufficient** — `evidenceSufficiency == "sufficient"`.
   `insufficient` / `limited` runs are kept in the measurement trail but never
   counted toward the reproduction requirement.
3. **Comparable task shapes** — for every role considered for model preference,
   the set of task capability shapes attempted by that role is identical across
   all contributing runs. Runs with mixed or differing shapes are not compared
   for model ranking.
4. **At least two runs** — `MIN_EVIDENCE_RUNS == 2`.
5. **At least two observations per candidate model** —
   `MIN_MODEL_OBSERVATIONS == 2`.

The optimizer does **not** claim causality. The basis stored on every new
profile version records:

* `observedRuns` / `comparableRuns`
* the exact `retrospectiveIds` that contributed
* per-role `comparability` verdicts (comparable / reason)
* the `evidenceGate` constants (`minRuns`, `requiredSufficiency`,
  `minObservationsPerModel`)
* an explicit `evidenceDesign` note that the comparison is observational

## Model policy guardrail

Each team profile carries a `modelPolicy.allowedModels` list. It is seeded the
first time the profile is touched from the models already present in the team's
role configuration. Automatic optimization may only select models inside that
list; it can never introduce a model class the team was never authorized to run
(even if observations from outside the list somehow exist).

If `modelPolicy` is missing (legacy profile), the same set is derived from the
current config's role models.

## What the optimizer may change

The optimizer may only produce diffs in these allow-listed areas:

* `modelPreferences.<role>` and `roles[].model` (within `modelPolicy`)
* `assignmentPreferences.retryStrategy` (only `same_member` or
  `fresh_member_when_available`)
* `verification.requireIndependentReview` (only `false` → `true` tightening)

It can **never** change role names, capabilities, topology, permission grants,
budgets, concurrency limits, or any other policy field. This is checked both
when a candidate is generated and again when a pending suggestion is applied.

## Profile versions and running-profile immutability

Every change creates a new immutable profile version; older versions are never
rewritten. A version is created by either:

* `retrospective_optimization` — automatic, after comparable evidence is met.
* `suggestion_applied` — user explicitly applies a pending suggestion.
* `rollback` — user restores an older version as a new version.
* `baseline` — materialized for a legacy team document that had no profile.

`team.apply` stores `team_id` and `team_profile_version` on the target Swarm.
If the Swarm is already linked to a version, applying the same team with a
newer version is refused with `Conflict`: *new profile versions only affect
future runs*. The currently running Swarm keeps its original member model hints,
capabilities and constraints.

## User controls

* `team.profile.pin` — fixes the effective version; automatic optimization can
  only create a pending suggestion, never apply it.
* `team.profile.unpin {applyPending?}` — clears the pin and optionally applies
  the pending suggestion. If the pending suggestion violates the current
  guardrails (e.g. a tampered or stale document), it is discarded with a
  `profile.suggestion_discarded` event instead of being applied or crashing.
* `team.profile.applySuggestion` — applies a pending suggestion only when the
  profile is not pinned and the diff passes the guardrails.
* `team.profile.rollback` — appends a new version restoring an older config,
  clears any pin, and clears any pending suggestion.
* `team.profile.auto {enabled}` — pauses or resumes automatic optimization.

## Events emitted

* `retrospective.generated`
* `profile.pinned`
* `profile.unpinned`
* `profile.suggestion_pending`
* `profile.suggestion_discarded` — a suggestion was refused or stale
* `profile.version_created`
* `profile.rolled_back`
* `profile.auto_optimize_changed`
* `profile.optimization_blocked` — defensive: the optimizer produced a
  candidate that failed the guardrails (should not happen in normal use)

## Testing

Integration tests live in `crates/tango-swarm/tests/support/team_learning.rs`:

* `retrospectives_feed_pinned_versioned_profiles_with_safe_rollback_and_isolation`
  — baseline happy path, pin/unpin, rollback, immutability of earlier versions.
* `optimization_requires_comparable_task_shapes_across_runs` — runs with
  different task shapes do not produce a model ranking (retry preference may
  still change) and the incomparable run remains in the measurement trail.
* `limited_evidence_runs_are_excluded_from_model_evidence` — `limited` runs are
  recorded but excluded from the comparison pool.
* `guardrails_reject_unsafe_suggestions_and_handle_legacy_entries` — tampered
  suggestions are refused and discarded; legacy-style suggestions apply when
  their diff is within the allow-list; running swarms keep their linked version;
  legacy team documents without a profile materialize a safe baseline.

## Known boundaries

* The optimizer only considers model preference, retry strategy and review
  tightening. Topology/organization optimization is not part of this slice.
* Model policy is seeded from existing role models; widening the set is a
  user-level profile change outside automatic optimization.
* Cross-project learning is explicitly blocked by `projectScopeHash`.
