# Swarm Phase 2: Non-Git General Work Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver a complete `research-analysis` workflow that plans, executes, independently reviews, and completes a non-coding task without a Git repository, worktree, compiler, or code-test suite.

**Architecture:** Keep the generic Swarm runtime model and software-delivery planner intact. Add a bounded template-selected research-analysis plan with `research`/`analysis`/`review` capability requirements, then make workers use an isolated runtime-managed task workspace and non-code prompt/evidence contract when no project root is configured. Prove create/dispatch/deliver/review/completion through the real runtime RPC and worker paths.

**Tech Stack:** Rust workspace (`tango-swarm`), SQLite-backed runtime, existing RPC integration-test harness, `tango-guard docs-check`.

---

## Security and Acceptance Invariants

1. **Independent review:** the research/analysis producer and reviewer are distinct runtime members. Review assignment cannot select an implementer or the same member that performed the work. If no independent review-capable member exists, the task remains in `review` with an explicit blocking reason; never silently downgrade to self-review.
2. **Workspace confinement:** a no-Git workspace is rooted under the runtime-managed task workspace directory, with deterministic ownership by `(swarmId, taskId)` and safe handling of concurrent starts/retries. Canonicalize and verify every resolved path after creation; reject symlink/reparse-point redirection, pre-existing untrusted roots, cross-task collisions, and paths escaping the runtime-owned root. Register it with worker writer guards and platform sandbox writable roots. Preserve network denial (`bwrap --unshare-net`, macOS deny-network sandbox, Windows AppContainer without network). Test filesystem write denial to the runtime DB/root and other tasks, not only process cwd.
3. **Verifiable report artifacts:** a worker writes an actual report file, then the Runtime/object store computes and verifies SHA-256 from its bytes before a deliverable can reference it. A prose-only summary or fabricated digest is not sufficient objective artifact evidence for the P2 acceptance test. Reject empty, missing, changed, or path-escaped artifacts. Bind report review and acceptance to that stored artifact version.
4. **Single planning contract:** use the existing `templateId`/catalog selection as the source for the plan strategy; do not introduce a second, ambiguous strategy flag unless required by current API shape. `define`, `create`, and `plan` must demonstrate field-for-field parity for generated task refs, dependencies, capabilities, and acceptance. Explicit caller task arrays stay caller-authorized inputs and are not claimed to be auto-generated non-code plans.

## Files and Ownership

- `crates/tango-swarm/src/templates.rs` — built-in research template and its declared workflow/role metadata.
- `crates/tango-swarm/src/collab.rs` — template-aware plan preview, create and plan RPC behavior.
- `crates/tango-swarm/tests/support/templates.rs`, `planner.rs` — template, DAG, preview parity and no-code capability tests.
- `crates/tango-swarm/src/main.rs` — non-Git worker workspace, prompt, deliverable capture and review cwd.
- `crates/tango-swarm/tests/support/worker_e2e.rs` — real no-Git worker/reviewer tests.
- `crates/tango-swarm/tests/support/general_work.rs` (or existing planner fixture if harness constraints require) — end-to-end research workflow with objective evidence and no integration queue.
- `crates/tango-swarm/Cargo.toml` — add an integration target only if a separate test fixture file is created.
- `docs/handbook.md`, `docs/reference.md`, `README.md` — user-visible general-work contract.
- `docs/superpowers/specs/swarm/022-team-templates.md`, `040-roadmap.md` — accurately mark the Phase 2 slice delivered while leaving later Phase 2 capabilities explicitly open.

## Task 1 — Research Template Planning Contract

- [ ] Add a failing test that an explicit `research-analysis` create plan is multi-step and uses only `research`, `analysis`, and `review` capabilities.
- [ ] Add a failing test that `swarm.define` and `swarm.create` preview the same task graph and roles for that template.
- [ ] Add a failing test that automatic research/market-analysis goal matching selects this workflow while software goals still select software-delivery.
- [ ] Implement the smallest template field or strategy discriminator needed to select research planning; preserve serialized template compatibility and software defaults.
- [ ] Add a distinct review-capable researcher role or member; do not overload an analysis producer as its own independent reviewer.
- [ ] Verify template export/import roundtrip and strict validation with the added strategy metadata.

## Task 2 — Template-Aware Planner RPC

- [ ] Add failing `swarm.plan` tests for the research mode and its mode response.
- [ ] Make `swarm.create`, `swarm.define`, and `swarm.plan` use the same selected plan strategy and exact DAG.
- [ ] Ensure generated research tasks do not request `code` or `test`; retain the current software plan unchanged.
- [ ] Run template/planner targeted suites.

## Task 3 — Non-Git Worker and Reviewer

- [ ] Add failing worker tests with no `projectRoot` and no worktree proving the worker cwd is a runtime-managed workspace, not the caller's cwd.
- [ ] Add failing review test for a no-Git assignment.
- [ ] Use a deterministic per-task workspace rooted beneath the Swarm root and reject traversal/escaping paths.
- [ ] Make the worker prompt describe research/analysis output and evidence requirements rather than Git commits and code tests.
- [ ] Keep OS network sandbox enforcement unchanged.
- [ ] Verify worker-created report artifacts/deliverables provide objective L1 evidence, and independent review never uses the implementer's identity.

## Task 4 — Real End-to-End Acceptance

- [ ] Create a test through `RunningServer`/`Client` that creates the research template without `projectRoot`, dispatches the research task, records evidence-backed report deliverables, completes dependencies, and finishes independent review.
- [ ] Assert no `worktree.create`, branch, or `integration_queue` record is created.
- [ ] Assert the completed Swarm has objective acceptance evidence and remains subject to existing permission, budget and quality gates.
- [ ] Run the new test repeatedly only if needed to diagnose timing; prefer deterministic wait conditions.

## Task 5 — Docs, Full Verification, Commit

- [ ] Document `research-analysis` planning, no-Git worker workspace, deliverable evidence, independent review, and current boundaries in handbook/reference/README as appropriate.
- [ ] Update spec status only for behaviors actually delivered; explicitly leave five-layer evidence memory, recursive long-term teams, and other scenarios unimplemented.
- [ ] Run `cargo test --locked -p tango-swarm --no-fail-fast`, `cargo test --manifest-path tui/Cargo.toml`, `cargo build -p tango-guard`, and `target/debug/tango-guard docs-check`.
- [ ] Run Linux/macOS/Windows VM tests for affected `tango-swarm` changes; report actual platform coverage and do not infer remote CI results.
- [ ] Review staged paths and secret-scan count, commit the finished implementation in this worktree, and do not push or merge without an explicit request.

## Scope Boundary

This slice is not the entirety of Phase 2. It does not implement five-layer evidence memory, generalized long-term team delegation, new MCP capability primitives, all scenario templates, or speculative learning/arbitration enhancements. It must not weaken sandboxing or claim that hosted CI passed when it did not.
