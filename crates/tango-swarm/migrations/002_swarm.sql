-- M1 task collaboration and governance domain tables.

CREATE TABLE swarms (
  id TEXT PRIMARY KEY,
  goal TEXT NOT NULL,
  goal_version INTEGER NOT NULL DEFAULT 1,
  acceptance_json TEXT NOT NULL DEFAULT '[]',
  autonomy TEXT NOT NULL CHECK(autonomy IN ('guarded','autonomous','supervised')),
  topology TEXT NOT NULL DEFAULT 'adaptiveHybrid',
  template_id TEXT,
  template_version INTEGER,
  state TEXT NOT NULL CHECK(state IN ('created','running','pause_requested','paused','completed','failed','cancelled')),
  budget_cny REAL NOT NULL DEFAULT 0 CHECK(budget_cny >= 0),
  spent_cny REAL NOT NULL DEFAULT 0 CHECK(spent_cny >= 0),
  max_members INTEGER NOT NULL DEFAULT 16 CHECK(max_members > 0),
  max_concurrency INTEGER NOT NULL DEFAULT 4 CHECK(max_concurrency > 0),
  max_attempts INTEGER NOT NULL DEFAULT 3 CHECK(max_attempts > 0),
  recursion_depth INTEGER NOT NULL DEFAULT 0,
  parent_swarm_id TEXT REFERENCES swarms(id),
  integration_branch TEXT,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);

CREATE TABLE swarm_members (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  role TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'ephemeral' CHECK(kind IN ('persistent','ephemeral','attached')),
  name TEXT NOT NULL,
  capabilities_json TEXT NOT NULL DEFAULT '[]',
  allowed_dirs_json TEXT NOT NULL DEFAULT '[]',
  allowed_tools_json TEXT NOT NULL DEFAULT '[]',
  model TEXT,
  status TEXT NOT NULL CHECK(status IN ('idle','busy','paused','stopped')),
  process_id TEXT,
  session_id TEXT,
  last_heartbeat_ms INTEGER,
  budget_cny REAL NOT NULL DEFAULT 0 CHECK(budget_cny >= 0),
  spent_cny REAL NOT NULL DEFAULT 0 CHECK(spent_cny >= 0),
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX swarm_members_by_swarm ON swarm_members(swarm_id, status);

CREATE TABLE tasks (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  title TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK(status IN ('pending','ready','assigned','in_progress','blocked','review','completed','failed','rework','paused','cancelled')),
  priority INTEGER NOT NULL DEFAULT 0,
  risk TEXT NOT NULL DEFAULT 'low' CHECK(risk IN ('low','medium','high')),
  assignee_member_id TEXT REFERENCES swarm_members(id),
  attempt INTEGER NOT NULL DEFAULT 0,
  max_attempts INTEGER,
  acceptance_json TEXT NOT NULL DEFAULT '[]',
  required_capabilities_json TEXT NOT NULL DEFAULT '[]',
  worktree_path TEXT,
  branch TEXT,
  review_passed INTEGER NOT NULL DEFAULT 0,
  reviewed_by TEXT,
  lease_id TEXT,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX tasks_by_swarm ON tasks(swarm_id, status, priority DESC, created_at_ms);

CREATE TABLE task_dependencies (
  task_id TEXT NOT NULL REFERENCES tasks(id),
  depends_on_task_id TEXT NOT NULL REFERENCES tasks(id),
  PRIMARY KEY (task_id, depends_on_task_id)
);

CREATE TABLE task_leases (
  lease_id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id),
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  member_id TEXT NOT NULL REFERENCES swarm_members(id),
  attempt INTEGER NOT NULL,
  fencing_token INTEGER NOT NULL,
  expires_at_ms INTEGER NOT NULL,
  workspace TEXT,
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','released','revoked','expired')),
  created_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER
);
CREATE UNIQUE INDEX task_leases_one_active ON task_leases(task_id) WHERE status = 'active';
CREATE INDEX task_leases_by_expiry ON task_leases(status, expires_at_ms);

CREATE TABLE task_attempts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id TEXT NOT NULL REFERENCES tasks(id),
  member_id TEXT,
  attempt INTEGER NOT NULL,
  reason TEXT,
  model TEXT,
  started_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER,
  result TEXT,
  evidence_json TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE messages (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  task_id TEXT,
  sender_member_id TEXT,
  recipient_member_id TEXT,
  group_name TEXT,
  intent TEXT NOT NULL CHECK(intent IN ('request','reply','notification','proposal','decision','context_ref','ack')),
  correlation_id TEXT,
  payload_json TEXT NOT NULL DEFAULT '{}',
  priority INTEGER NOT NULL DEFAULT 0,
  idempotency_key TEXT,
  status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','delivered','processed','rejected','expired')),
  created_at_ms INTEGER NOT NULL,
  expires_at_ms INTEGER,
  UNIQUE(swarm_id, idempotency_key)
);
CREATE INDEX messages_by_swarm ON messages(swarm_id, created_at_ms);

CREATE TABLE deliverables (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  task_id TEXT NOT NULL REFERENCES tasks(id),
  member_id TEXT,
  kind TEXT NOT NULL,
  digest TEXT,
  ref_uri TEXT,
  summary TEXT NOT NULL DEFAULT '',
  evidence_json TEXT NOT NULL DEFAULT '{}',
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX deliverables_by_task ON deliverables(task_id, created_at_ms);

CREATE TABLE acceptance_states (
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  criterion_id TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','satisfied','failed','blocked')),
  evidence_json TEXT NOT NULL DEFAULT '{}',
  updated_by TEXT,
  updated_at_ms INTEGER NOT NULL,
  PRIMARY KEY(swarm_id, criterion_id)
);

CREATE TABLE handoff_packages (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id),
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  version INTEGER NOT NULL,
  from_member_id TEXT,
  to_member_id TEXT,
  package_json TEXT NOT NULL,
  acknowledged_at_ms INTEGER,
  created_at_ms INTEGER NOT NULL,
  UNIQUE(task_id, version)
);

CREATE TABLE action_ledger (
  id TEXT PRIMARY KEY,
  swarm_id TEXT,
  task_id TEXT,
  actor TEXT NOT NULL,
  action_kind TEXT NOT NULL,
  risk TEXT NOT NULL DEFAULT 'read_only' CHECK(risk IN ('read_only','idempotent_write','compensable','irreversible','high_risk')),
  idempotency_key TEXT,
  target_service TEXT,
  params_digest TEXT,
  state TEXT NOT NULL DEFAULT 'intended' CHECK(state IN ('intended','dispatched','succeeded','failed','unknown','compensated','denied')),
  authorization TEXT,
  approval_id TEXT,
  external_evidence_json TEXT NOT NULL DEFAULT '{}',
  compensation_for TEXT,
  result_json TEXT NOT NULL DEFAULT '{}',
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);

CREATE TABLE approvals (
  id TEXT PRIMARY KEY,
  swarm_id TEXT,
  task_id TEXT,
  kind TEXT NOT NULL,
  requested_by TEXT,
  subject_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','approved','denied','expired')),
  decided_by TEXT,
  reason TEXT,
  created_at_ms INTEGER NOT NULL,
  decided_at_ms INTEGER
);

CREATE TABLE integration_queue (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  task_id TEXT NOT NULL REFERENCES tasks(id),
  deliverable_id TEXT,
  branch TEXT,
  status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','integrating','merged','conflict','failed')),
  detail TEXT,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);

CREATE TABLE resource_usage (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  swarm_id TEXT,
  member_id TEXT,
  task_id TEXT,
  kind TEXT NOT NULL,
  amount REAL NOT NULL,
  unit TEXT,
  at_ms INTEGER NOT NULL
);
