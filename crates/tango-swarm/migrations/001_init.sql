CREATE TABLE schema_migrations (
  version INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  checksum TEXT NOT NULL,
  applied_at_ms INTEGER NOT NULL
);
CREATE TABLE runtime_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL UNIQUE,
  occurred_at_ms INTEGER NOT NULL,
  kind TEXT NOT NULL,
  actor_json TEXT NOT NULL DEFAULT '{}',
  swarm_id TEXT,
  task_id TEXT,
  payload_json TEXT NOT NULL
);
CREATE INDEX events_by_swarm ON events(swarm_id, seq);
CREATE INDEX events_by_task ON events(task_id, seq);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TABLE objects (
  digest TEXT PRIMARY KEY CHECK(length(digest)=64),
  size INTEGER NOT NULL CHECK(size >= 0),
  created_at_ms INTEGER NOT NULL
);
CREATE TABLE object_refs (
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  role TEXT NOT NULL,
  digest TEXT NOT NULL REFERENCES objects(digest),
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY(owner_kind, owner_id, role, digest)
);
CREATE INDEX object_refs_by_digest ON object_refs(digest);
CREATE TABLE supervised_processes (
  id TEXT PRIMARY KEY,
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  pid INTEGER,
  boot_key TEXT,
  spec_json TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('starting','running','exited','stopped','failed','unknown')),
  started_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER,
  exit_json TEXT
);
CREATE INDEX supervised_processes_state ON supervised_processes(state);
