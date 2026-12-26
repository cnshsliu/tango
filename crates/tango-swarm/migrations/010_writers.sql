-- Persistent active-writer registrations. A registered writer owns the task workspace until it
-- explicitly confirms its process stopped, even if its lease was revoked or expired.

CREATE TABLE task_writers (
  writer_id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  member_id TEXT NOT NULL REFERENCES swarm_members(id),
  task_id TEXT NOT NULL REFERENCES tasks(id),
  kind TEXT NOT NULL CHECK(kind IN ('task','review')),
  lease_id TEXT REFERENCES task_leases(lease_id),
  fencing_token INTEGER,
  created_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER
);
CREATE UNIQUE INDEX task_writers_one_active_per_task ON task_writers(task_id) WHERE ended_at_ms IS NULL;
CREATE INDEX task_writers_active_by_swarm ON task_writers(swarm_id) WHERE ended_at_ms IS NULL;
