-- Phase 3 cross-machine workers: node registry, admission allowlist and capacity
-- reservations (design 040 §Phase 3, 036, 039).
--
-- The Runtime is the only authority over node state. `remote_nodes.status`,
-- liveness and the gateway session binding are written solely by the RPC
-- adapter that owns the authenticated transport channel (OpenSSH gateway with
-- a per-node forced command) and by the Engine's recovery sweep -- never from
-- a node's own message. Remote nodes receive no SQLite path, no runtime socket
-- and no auth token; every row below lives in the coordinator's store.
--
-- Registered as schema version 17 (16 is taken by the concurrent memory
-- slice); the file keeps its Phase 3 name. See docs/swarm-remote-scheduler.md.

-- Operator allowlist. A node can only register against a pinned gateway
-- identity that has an active admission, and every capability, grant and
-- capacity it declares is clamped to the ceiling stored here. No row means
-- registration is refused; `revoked_at_ms` freezes the node (no new claims) and
-- forces release of what it holds.
CREATE TABLE remote_node_admissions (
  identity TEXT PRIMARY KEY,
  display_name TEXT NOT NULL DEFAULT '',
  capabilities_json TEXT NOT NULL DEFAULT '[]',
  allowed_dirs_json TEXT NOT NULL DEFAULT '[]',
  allowed_tools_json TEXT NOT NULL DEFAULT '[]',
  max_concurrency INTEGER NOT NULL DEFAULT 1 CHECK(max_concurrency >= 0),
  cpu_cores INTEGER NOT NULL DEFAULT 0 CHECK(cpu_cores >= 0),
  memory_mb INTEGER NOT NULL DEFAULT 0 CHECK(memory_mb >= 0),
  gpu_count INTEGER NOT NULL DEFAULT 0 CHECK(gpu_count >= 0),
  -- Per-node spend-authority cap: the total value of held reservations on this
  -- node may never exceed max_reserved_cny, and a single claim may never
  -- exceed max_lease_cny. 0 means "no spend authority" and blocks claims.
  max_reserved_cny REAL NOT NULL DEFAULT 0 CHECK(max_reserved_cny >= 0),
  max_lease_cny REAL NOT NULL DEFAULT 0 CHECK(max_lease_cny >= 0),
  -- When 1 the node must report OS-enforced confinement to take a high-risk task.
  require_confined INTEGER NOT NULL DEFAULT 1 CHECK(require_confined IN (0,1)),
  added_by TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  revoked_at_ms INTEGER
);

-- Runtime-authoritative node registry.
CREATE TABLE remote_nodes (
  node_id TEXT PRIMARY KEY,
  -- Gateway-verified identity (user@host plus pinned host key). Unique: two
  -- node ids can never share one authenticated channel identity.
  identity TEXT NOT NULL UNIQUE,
  display_name TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'registered'
    CHECK(status IN ('registered','online','draining','stale','offline','suspended','revoked')),
  -- Registration facts, clamped to the admission ceiling. Configuration only:
  -- these never authorize a claim by themselves and a node cannot widen them.
  os TEXT NOT NULL DEFAULT '',
  arch TEXT NOT NULL DEFAULT '',
  runtime_version TEXT NOT NULL DEFAULT '',
  protocol_version INTEGER NOT NULL DEFAULT 0 CHECK(protocol_version >= 0),
  capabilities_json TEXT NOT NULL DEFAULT '[]',
  allowed_dirs_json TEXT NOT NULL DEFAULT '[]',
  allowed_tools_json TEXT NOT NULL DEFAULT '[]',
  sandbox_enforced INTEGER NOT NULL DEFAULT 0 CHECK(sandbox_enforced IN (0,1)),
  max_concurrency INTEGER NOT NULL DEFAULT 0 CHECK(max_concurrency >= 0),
  cpu_cores INTEGER NOT NULL DEFAULT 0 CHECK(cpu_cores >= 0),
  memory_mb INTEGER NOT NULL DEFAULT 0 CHECK(memory_mb >= 0),
  gpu_count INTEGER NOT NULL DEFAULT 0 CHECK(gpu_count >= 0),
  max_reserved_cny REAL NOT NULL DEFAULT 0 CHECK(max_reserved_cny >= 0),
  max_lease_cny REAL NOT NULL DEFAULT 0 CHECK(max_lease_cny >= 0),
  -- Session fencing: monotonic per authenticated channel generation handed out
  -- by the adapter. A claim is only valid inside the generation it was granted
  -- in; a newer generation fences every worker from the older one.
  gateway_session_id TEXT,
  gateway_generation INTEGER NOT NULL DEFAULT 0 CHECK(gateway_generation >= 0),
  gateway_fingerprint TEXT NOT NULL DEFAULT '',
  -- `last_seen_ms` is the last gateway observation (trusted). `last_node_ping_ms`
  -- is the node's own heartbeat (hint only; it never sets status or liveness).
  last_seen_ms INTEGER,
  last_node_ping_ms INTEGER,
  lease_ttl_ms INTEGER NOT NULL DEFAULT 45000 CHECK(lease_ttl_ms > 0),
  timeout_ms INTEGER NOT NULL DEFAULT 90000 CHECK(timeout_ms > 0),
  status_reason TEXT NOT NULL DEFAULT '',
  status_changed_at_ms INTEGER NOT NULL,
  registered_at_ms INTEGER NOT NULL,
  registered_by TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX remote_nodes_by_status ON remote_nodes(status, last_seen_ms);
CREATE INDEX remote_nodes_by_seen ON remote_nodes(last_seen_ms);

-- A member bound to a node runs on that node, not on this host. The local
-- scheduler must skip these rows (dispatch hook in docs/swarm-remote-scheduler.md);
-- remote work only arrives through `node.claim`, which re-checks the same
-- capability / directory / tool / sandbox policy. Unbinding (ON DELETE SET NULL)
-- is only reachable once the node holds nothing, because reservations and
-- leases reference the node.
ALTER TABLE swarm_members ADD COLUMN node_id TEXT
  REFERENCES remote_nodes(node_id) ON DELETE SET NULL;
CREATE INDEX swarm_members_by_node ON swarm_members(node_id) WHERE node_id IS NOT NULL;

-- Capacity and budget held by one granted claim. `used` capacity and `reserved`
-- budget are always computed as SUM over state='held' rows, so there is no
-- denormalized counter that can drift. One hold per lease id (lease ids are
-- never reused), which also makes a double reservation impossible.
CREATE TABLE remote_reservations (
  reservation_id TEXT PRIMARY KEY,
  node_id TEXT NOT NULL REFERENCES remote_nodes(node_id) ON DELETE CASCADE,
  lease_id TEXT NOT NULL REFERENCES task_leases(lease_id),
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  task_id TEXT NOT NULL REFERENCES tasks(id),
  member_id TEXT NOT NULL REFERENCES swarm_members(id),
  gateway_generation INTEGER NOT NULL DEFAULT 0 CHECK(gateway_generation >= 0),
  cpu INTEGER NOT NULL DEFAULT 1 CHECK(cpu >= 0),
  memory_mb INTEGER NOT NULL DEFAULT 0 CHECK(memory_mb >= 0),
  gpu INTEGER NOT NULL DEFAULT 0 CHECK(gpu >= 0),
  amount_cny REAL NOT NULL DEFAULT 0 CHECK(amount_cny >= 0),
  state TEXT NOT NULL DEFAULT 'held' CHECK(state IN ('held','released')),
  created_at_ms INTEGER NOT NULL,
  released_at_ms INTEGER,
  release_reason TEXT,
  UNIQUE(lease_id)
);
CREATE INDEX remote_reservations_held_by_node ON remote_reservations(node_id, state);
CREATE INDEX remote_reservations_by_task ON remote_reservations(task_id, state);
