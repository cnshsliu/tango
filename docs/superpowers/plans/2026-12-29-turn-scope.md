# Turn scope implementation plan

Goal: constrain simple queries before dispatch without removing tools from implementation tasks.

- [ ] Exercise the real Rust Agent loop with a scripted model attempting unrelated maintenance, equivalent probes and a follow-up mutation.
- [ ] Classify the original prompt locally, restrict schemas and check calls before dispatch. Keep one result per ID. Bound lookup time and final answer; retain existing hook and permission checks. Reuse only consecutive safe snapshots within a batch.
- [ ] Provide a deterministic local build/install and release preparation/check script with disposable fixtures. Never publish automatically.
- [ ] Document limits, run Rust and packaging regressions, verify the diff and release binaries.
