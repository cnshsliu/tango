# Swarm Phase 3 organization design

Phase 3 keeps the Runtime as the sole authority and SQLite writer. Organization
management is a design boundary, not a remote-worker trust shortcut.

## Tenancy and roles

An organization owns swarms, node admissions, budgets, policy ceilings and audit
retention. Users receive scoped roles: **owner** manages organization policy,
**operator** admits/drains/revokes nodes and manages budgets, **coordinator**
creates and schedules swarms, **reviewer** approves deliverables, and **worker**
can only execute a Runtime-issued lease. Every mutation records actor, scope,
reason and correlation id in the event log.

## Recursive delegation

A child swarm inherits the parent capability, directory, tool, concurrency and
budget ceilings. It cannot widen any ceiling, address a sibling's private data,
or promote evidence outside its scope. Delegation has an explicit deadline,
lineage anchor and return/rework decision. Arbitration at the common ancestor
redacts party-identifying evidence before review and cannot increase authority.

## Remote node boundary

A node is admitted by identity and operator policy. OpenSSH forced-command
transport injects the identity and pins the session; the node cannot provide
`gatewayEvidence`, a SQLite path, a Runtime socket, a token, or a local path.
`remote.connect` requires protocol version 1 and is clamped to admission grants.
Claims reserve capacity and budget atomically. Reconnect, restart, timeout and
explicit disconnect fence the old lease. Workers have no direct database access
and remain inside the OS-enforced network-deny sandbox.

## Organization lifecycle

Admission is provisioned -> online -> draining/stale -> offline, with revoke as
a terminal operator action until re-admission. Budget reservations are released
on finish, fail, disconnect, timeout or Runtime restart. Cross-organization
requests are rejected before any row mutation. Future implementation work must
add authenticated user/org identity to the Runtime API rather than trusting
worker-supplied fields.

This document deliberately does not claim a production multi-user identity
provider or a cross-machine deployment; those require an organization-level
identity service and deployment acceptance test.
