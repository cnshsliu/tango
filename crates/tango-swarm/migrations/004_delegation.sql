-- Swarm-of-Swarms delegation lineage, capability ceilings and budget reservations.

CREATE TABLE delegations (
  id TEXT PRIMARY KEY,
  parent_swarm_id TEXT NOT NULL REFERENCES swarms(id),
  child_swarm_id TEXT NOT NULL UNIQUE REFERENCES swarms(id),
  objective TEXT NOT NULL,
  acceptance_json TEXT NOT NULL DEFAULT '[]',
  allowed_capabilities_json TEXT NOT NULL DEFAULT '[]',
  allowed_dirs_json TEXT NOT NULL DEFAULT '[]',
  allowed_tools_json TEXT NOT NULL DEFAULT '[]',
  budget_cny REAL NOT NULL DEFAULT 0 CHECK(budget_cny >= 0),
  deadline_at_ms INTEGER,
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','returned','rework','rejected','cancelled','expired')),
  decision_by TEXT,
  decision_reason TEXT,
  summary TEXT,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL
);
CREATE INDEX delegations_by_parent ON delegations(parent_swarm_id, status);
CREATE INDEX delegations_by_child ON delegations(child_swarm_id);
