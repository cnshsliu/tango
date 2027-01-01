# Tango HQ 2.0 — shared collaboration office

Design for review · 2027-01-01 · **architecture/product design only**. No code, schema or deployment changes are authorized by this design note.

## Product direction

Tango HQ 2.0 supports personal, shared-team and cross-machine collaboration in **local, enterprise-private and SaaS deployments**. The browser, desktop and mobile HQ and the TUI are clients; they do not become independent state authorities. Swarm Runtime remains authoritative for agent/task execution, budgets, approval, audit, acceptance and recovery. A collaboration service owns human identity, organization/office membership, presence and ephemeral room state. A durable collaboration ledger owns human-authored messages, decisions, invitations and policy changes. HQ presents the same authorized Runtime facts and actions as TUI.

**Current baseline, not the target:** HQ is a loopback Dashboard client. The per-Swarm `owner:<swarm>` represents a local operator, not an independently authenticated person. Reuse `message.direct`, `message.discuss`, `message.list`, takeover and handback semantics; do not map every collaborator to that operator. Organization membership, named human login, the connector and shared presence below are proposed capabilities. Runtime remains the source for existing Swarm discussions and decisions; the collaboration ledger references their IDs rather than maintaining a second writable copy.

### Deployment modes

| Mode | Human collaboration service | Runtime/agent data | Connectivity |
|---|---|---|---|
| Local | One-user local gateway, loopback-only by default | Local Runtime and encrypted local store | No inbound network exposure |
| Enterprise private | Customer-operated gateway/control plane, identity provider integration, isolated tenant store | Customer-managed Runtime, storage, secrets and model routes | Private network / VPN / customer ingress |
| SaaS | Hosted multi-tenant collaboration control plane | Explicitly selected customer Runtime placement; not implicitly colocated with SaaS | Outbound authenticated Runtime connector or private agent |

Same workspace, identity, membership, authorization and audit contracts in every mode. Do not forward or share the local Runtime `auth.token` as an internet identity. SaaS tenant data, enterprise customer data and local profiles must remain cryptographically and logically isolated. Offline/reconnect behavior must be explicit; no queued privileged mutation is automatically replayed.

## Actors and identity

Humans have stable IDs from local account, enterprise IdP or SaaS identity. Membership is scoped independently to organization, office and project; do not infer project authority from presence in an office. Initial roles: owner, admin, manager, developer, reviewer, observer, guest and AI agent service identity. Roles are templates for explicit capabilities, not bypasses: Runtime/authorization service checks every mutation and returns a durable decision record. Guest invitations are scoped (office/project, read/chat/action capabilities, expiry, revocation); no public bearer deep links containing auth tokens. Service identities, workers and humans remain distinguishable in audit. Project and office content access must be checked server-side on every subscription/read/write, not just hidden in 3D.

## Live shared office

Separate ephemeral presence/movement from durable events. Presence uses per-tenant/per-office channels, short leases, sequence/version, expiry and reconnect snapshot; it must not write task audit records or keep agents alive. Cap updates and rate per member and office, reject coordinates outside office bounds, smooth client-side, and fall back to static state after disconnect. Typing/activity animation derives only from fresh Runtime execution events under the current HQ signal policy; no fabricated busy state. Durable chat, meeting decisions, task changes, approvals, handoffs and acceptance use authenticated commands, idempotency, audit and explicit authorization. Never expose raw tool/terminal output through presence or broad room streams.

## Shared task and oversight workflow

1. Create/select an office and project; render exact membership and access scope.
2. Submit goal, plan and task changes through the same preview/confirm RPCs as TUI.
3. Start or diagnose workers using Runtime methods and show failures distinctly.
4. Monitor one cross-project, prioritized Needs Your Attention queue plus compact live progress/fees.
5. Open the exact blocker, evidence, attempts, deliverables and decision brief. TUI and HQ show same target identity and freshness.
6. Approval/retry/takeover/acceptance always requires appropriate human capability and explicit confirmation; re-read target/version/status before dispatch. Stale confirmations fail closed. Reviewers remain independent where required.
7. Inspect integrated deliverables, verify evidence, then record acceptance. Ready-to-deliver is never represented as published.
8. Reconnect by fetching fresh authorized state; never replay uncertain writes.

3D facilities: lobby/office directory, CEO attention desk, live status board, team workstations, project whiteboard, scoped approval desk, meeting room, delivery/review gallery, and accessible control panel. These are spatial routes to the shared workflow, not separate RPC semantics.

## Security, privacy and operations

- Tenant/workspace/office/project boundaries apply to list filters, subscriptions, IDs, artifacts, presence, exports and admin tools. Test cross-tenant and revoked-member access explicitly.
- Default deny, least privilege, expiring invitations, immediate revocation, MFA/SSO for deployed modes, CSRF/origin validation and replay-safe sessions.
- Encrypt data in transit and at rest; keep model/API secrets exclusively in Runtime/secret broker, never browser, presence payload, shared state or client logs.
- Audit actor, tenant, target ID, policy decision, reason, before/after version and result for every mutation; presence is short-lived and data-minimized.
- Define retention/deletion/export and customer data location per deployment; tenant deletion covers attachments, search indexes, backups and derived analytics.
- SaaS: tenant-aware quotas, noisy-neighbor limits and service health. Enterprise: customer backup/restore, keys and upgrade ownership. Local: no unexpected listener. All modes: circuit breakers, bounded subscriptions, backpressure, graceful reconnect and operator-visible degraded state.
- Accessibility: keyboard parity for core actions, screen-reader labels, reduced motion, color-independent state cues, mobile-friendly hit targets, readable non-3D fallback.
- Performance budget and concrete device matrix are implementation acceptance criteria, established by profiling rather than assumed FPS claims.

## Architecture boundary

```text
Web / Desktop / Mobile 3D HQ ─┐
Tango TUI                    ─┼─ Authenticated Collaboration API ─ Tenant/office membership + presence
                              │                                    └ Durable collaboration/audit events
                              └─ Authorized Runtime API / connector ─ Swarm Runtime (execution authority)
                                                                        └ Workers / models / secret broker
```

The gateway brokers user identity and scoped access; it does not accept arbitrary Runtime RPC or impersonate a Runtime owner. Runtime connector authenticates a named deployment and binds it to one tenant/workspace; command authorization carries the human principal and is independently validated. Durable state changes are atomic with audit/outbox. Presence is ephemeral and cannot authorize a mutation.

## Alternatives and tradeoffs

1. **Recommended: shared identity/collaboration gateway with colocated or outbound Runtime connector.** Same contracts for local/private/SaaS, enables teams, avoids exposing Runtime tokens. Adds a new high-value security boundary and operational service.
2. **Directly expose Runtime/dashboard remotely.** Lowest initial code, but conflates one local bearer token with human identities, complicates revocation, tenant isolation and multi-user audit. Reject.
3. **SaaS-first rewrite with separate local product.** Fastest hosted prototype, but forks semantics, increases migration risk and fails consistent local/private operation. Reject.

## Delivery stages / gates

- **A — Foundations:** threat model, principals/capabilities, tenant/project scope, connector contract, data map, migration/export/retention plan, API/sequence diagrams, ADRs. Gate: security and product review; no open authz ambiguity.
- **B — Local shared office:** gateway with two real local human identities, invites, membership, reconnecting presence, durable chat/decisions, cross-account authorization regression; still no network ingress. Gate: two separate OS/browser profiles complete a real shared workflow with audit.
- **C — Enterprise private:** IdP, TLS/private ingress, customer-managed keys/backup, scoped Runtime connector, multi-office policies. Gate: deployment and restore drill plus penetration-style tenant isolation tests.
- **D — SaaS foundation:** tenant control plane, provisioning/billing/quotas/support and outbound Runtime connector. Gate: tenant isolation, deletion, failover/backpressure and operational readiness; only then enable external tenants.
- **E — HQ 2.0 parity/polish:** attention desk, tasks/whiteboard, decisions, delivery gallery, accessibility, mobile and measured performance. Gate: identical target IDs, decisions and outcomes in TUI and HQ; real-browser desktop/mobile screenshots and end-to-end accepted delivery.

Do not promise SaaS availability, performance or security certification until measured and reviewed.

## Open decisions required before implementation

1. SaaS Runtime placement: customer-operated connector, managed customer Runtime, or both? Recommendation: outbound customer connector first; defer managed runtimes until isolation/cost ownership is designed.
2. Human-authored decision/meeting retention and edit/delete policy? Recommendation: append-only audit with correction events; chat retention configurable by tenant, decisions non-destructive.
3. Organization vs office membership: can a human join multiple organizations? Recommendation: yes, with explicit tenant switch and no cross-tenant ambient presence.
4. Initial guest actions? Recommendation: read-only/selected chat only; no approval, task write, takeover or acceptance without named membership grant.
5. Presence retention? Recommendation: ephemeral (<60 sec after disconnect), no historical movement replay.

## Explicit non-goals for initial shared-office milestone

No public lobby, anonymous guests, federation between unrelated organizations, video/audio call platform, arbitrary code execution from the browser, automatic policy grants, or cross-tenant agent memory. Presence/avatars do not confer trust. These can be separately designed after the authenticated shared office is proven.
