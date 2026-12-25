-- M2 delivery: project/worktree context on swarms for Git-backed tasks.

ALTER TABLE swarms ADD COLUMN project_root TEXT;
ALTER TABLE swarms ADD COLUMN base_ref TEXT;

-- M3 secret broker references. Values are never stored here or in events.

CREATE TABLE secret_refs (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  source TEXT NOT NULL CHECK(source IN ('env_file','environment')),
  variable TEXT NOT NULL,
  swarm_id TEXT REFERENCES swarms(id),
  created_at_ms INTEGER NOT NULL,
  allowed_hosts_json TEXT NOT NULL DEFAULT '[]',
  inject_header TEXT NOT NULL DEFAULT 'Authorization',
  inject_format TEXT NOT NULL DEFAULT 'Bearer {value}'
);
