-- Scoped member sessions for Agent tool calls (hashes only; plaintext returned once).

CREATE TABLE member_sessions (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL REFERENCES swarms(id),
  member_id TEXT NOT NULL REFERENCES swarm_members(id),
  token_hash TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','revoked')),
  created_at_ms INTEGER NOT NULL,
  expires_at_ms INTEGER NOT NULL,
  revoked_at_ms INTEGER
);
CREATE INDEX member_sessions_by_member ON member_sessions(member_id, status);
