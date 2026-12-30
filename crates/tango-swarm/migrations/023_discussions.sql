-- Immutable owner posts. Each recipient's delivery/reply lives in messages.
CREATE TABLE discussion_posts (
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  thread_id TEXT NOT NULL,
  version INTEGER NOT NULL CHECK(version BETWEEN 1 AND 16),
  goal_version INTEGER NOT NULL,
  task_id TEXT REFERENCES tasks(id),
  request_json TEXT NOT NULL,
  audience_json TEXT NOT NULL,
  idempotency_key TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY(swarm_id,thread_id,version),
  UNIQUE(swarm_id,idempotency_key)
);
CREATE INDEX discussion_rate ON discussion_posts(swarm_id,created_at_ms);
