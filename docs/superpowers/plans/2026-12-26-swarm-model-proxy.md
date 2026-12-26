# Native model relay — implementation and verification

Use a private child stdio exchange, not a localhost listener (unreachable in the network sandbox) or a copy of the user's model catalog. `worker agent --model swarm/runtime` selects a synthetic OpenAI-compatible Tango model. The trusted worker wrapper holds the IPC connection and ephemeral session, fixes the assignment and relays only a model body. Each exchange is one bounded JSON line in each direction. The Runtime chooses the sole upstream using `swarm.modelProxy`, validates live grants and a fenced lease, journals intent and resolves a scoped Secret Broker reference. No direct network fallback. Buffer SSE for the existing Tango fold; don't persist prompts or raw responses in the ledger.

1. Test the transport in tango-core, including errors and model pinning, then integrate at selection and stream creation.
2. Test rejection before network in tango-swarm and authorize each `model.request` by active session, capability, task, swarm and explicit lease. Reuse broker policy, ledger and async dispatch.
3. Connect the worker subprocess pipes with bounded frames, sanitize its environment, and verify a local mock provider sees exactly the configured route. Exercise the real Tango headless binary and run package regressions.
4. Document opt-in configuration, limits, and platform coverage. Provider accounting/reservations are separate work.
