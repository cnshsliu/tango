# Remote scheduling and recovery

Schema 17 stores admissions, nodes and reservations on the coordinator. The Runtime is the only database writer. Use local operator RPCs for management; the [SSH gateway](swarm-remote-transport.md) accepts only the six worker methods.

## Scheduling a task

1. Admit one identity per worker key using `node.admit`. Set capabilities, concurrency, CPU, memory, GPU and CNY ceilings. A worker declaration cannot increase this grant. See [worker setup](swarm-remote-worker.md) for a CLI example.
2. Connect the worker once to register it. Create an implementer with `member.add` and `nodeId` equal to the admitted identity. An attached session cannot be bound this way. Local dispatch selects `node_id IS NULL`; a remote claim selects only members attached to its own node.
3. Create a general-work task with matching requirements. A worker pulls with `remote.claim`. Only ready tasks satisfying dependencies, scope, capabilities, permissions, capacity, sandbox and budget checks can receive a lease. Git worktrees are local. A one-slot process handles one claim per connection.
4. Read `node.capacity` for held and free resources, `node.assignments` for leases and `task.get` for the actual delivery and review state. A successful idle worker invocation is not a delivery.

The local Runtime also exposes `resource.setQuota` and `resource.quotas` for CPU cores, memory MB and GPU count. Active local leases reserve task-declared `cpu`, `memoryMb` and `gpu` demand; exhausted dimensions keep work queued and emit `task.dispatch_waiting`, while releasing a lease restores capacity automatically. Remote node reservations remain separate from this local ledger.

The claim transaction creates the attempt, lease and reservation together. It accounts for existing held reservations and CNY spend, checks per-lease and remaining budget limits and rolls back on a storage error. Reservation release is not a usage charge. `resource_usage` entries with explicit CNY units contribute to node spend through the member binding; token counts are not money.

The Runtime verifies every direct general prerequisite against its current attempt, deliverable, CAS reference, registered size and content digest. It refuses unverified inputs. Local handoff supports up to 16 reports of 256 KiB each; a serialized remote claim result must also fit 900 KiB. Split larger fan-in across tasks. The worker validates the input digests again. `remote.finish` submits report text, not a path or an asserted digest. The Runtime publishes it and applies normal task quality gates.

## Failure handling

Use `node.drain` for planned maintenance, `node.suspend` to stop scheduling, `node.resume` to restore an eligible node and `node.revoke` for retirement. A reconnect cannot undo an operator suspension. Session rotation, explicit disconnect, timeout and Runtime restart fence stale leases. A lost connection need not release its hold immediately: the coordinator reconciles it on reconnect or expiry. An eligible member can take another attempt; attempts exhausted cause a pause. Fencing prevents stale publication, not physical execution of a process on an unreachable host. Remote commands must tolerate retries and avoid untracked side effects.

Run `cargo test --locked -p tango-swarm --test remote --test remote_gateway` for migrated-store and local gateway tests, then the [two-machine acceptance run](swarm-ssh-e2e.md). Organization-level roles remain a [design](swarm-organization.md), not shipped multi-user authorization.
