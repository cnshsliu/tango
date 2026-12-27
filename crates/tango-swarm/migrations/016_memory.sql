-- Five-layer evidence memory (design 2026-12-23 §7): agent private, task, swarm
-- shared, project long-term and global experience layers. Entries are versioned,
-- provenance-aware knowledge records with confidence, lifecycle status, scope
-- restriction, dependency links and expiry/revalidation metadata.
-- Written only through trusted local operator RPC (`memory.*`); agents have no
-- direct access.
-- Schema version 16 (version 15 is `015_general_work.sql`).

CREATE TABLE memory_entries (
  id TEXT PRIMARY KEY,
  layer TEXT NOT NULL CHECK(layer IN ('agent','task','swarm','project','global')),
  -- Stable identity of the scope (layer plus the ids below); versions are unique
  -- per (scope_key, key). One row per version.
  scope_key TEXT NOT NULL,
  key TEXT NOT NULL,
  version INTEGER NOT NULL CHECK(version > 0),
  kind TEXT NOT NULL DEFAULT 'fact' CHECK(kind IN ('fact','conclusion','decision','interface_change','risk','failed_approach','preference')),
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  body_digest TEXT NOT NULL CHECK(length(body_digest)=64),
  status TEXT NOT NULL CHECK(status IN ('discovered','hypothesis','verified','confirmed','promoted','rejected','expired','revoked','superseded','stale')),
  -- Status a stale/expired entry returns to after successful revalidation.
  prior_status TEXT,
  confidence REAL NOT NULL DEFAULT 0.3 CHECK(confidence >= 0.0 AND confidence <= 1.0),
  -- Scope restriction: exactly the columns allowed for the layer are set.
  swarm_id TEXT REFERENCES swarms(id),
  member_id TEXT REFERENCES swarm_members(id),
  task_id TEXT REFERENCES tasks(id),
  project_digest TEXT,
  -- Relevance-based delivery: task and/or member ids the entry matters to;
  -- empty means every member of the scope.
  audience_json TEXT NOT NULL DEFAULT '[]',
  tags_json TEXT NOT NULL DEFAULT '[]',
  source_json TEXT NOT NULL DEFAULT '{}',
  provenance_json TEXT NOT NULL DEFAULT '{}',
  created_by TEXT NOT NULL,
  updated_by TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  expires_at_ms INTEGER,
  revalidate_after_ms INTEGER,
  last_revalidated_at_ms INTEGER,
  revalidation_count INTEGER NOT NULL DEFAULT 0,
  superseded_by TEXT,
  CHECK (
    (layer = 'agent'   AND swarm_id IS NOT NULL AND member_id IS NOT NULL AND task_id IS NULL AND project_digest IS NULL)
    OR (layer = 'task'    AND swarm_id IS NOT NULL AND member_id IS NULL AND task_id IS NOT NULL AND project_digest IS NULL)
    OR (layer = 'swarm'   AND swarm_id IS NOT NULL AND member_id IS NULL AND task_id IS NULL AND project_digest IS NULL)
    OR (layer = 'project' AND swarm_id IS NULL AND member_id IS NULL AND task_id IS NULL AND project_digest IS NOT NULL)
    OR (layer = 'global'  AND swarm_id IS NULL AND member_id IS NULL AND task_id IS NULL AND project_digest IS NULL)
  ),
  CHECK (prior_status IS NULL OR prior_status IN ('discovered','hypothesis','verified','confirmed','promoted')),
  UNIQUE(scope_key, key, version)
);
CREATE INDEX memory_by_scope ON memory_entries(scope_key, status, updated_at_ms);
CREATE INDEX memory_by_swarm ON memory_entries(swarm_id, layer, status);
CREATE INDEX memory_by_project ON memory_entries(project_digest, layer, status);
CREATE INDEX memory_by_superseded ON memory_entries(superseded_by) WHERE superseded_by IS NOT NULL;
CREATE INDEX memory_expires ON memory_entries(expires_at_ms) WHERE expires_at_ms IS NOT NULL;
CREATE INDEX memory_revalidate_due ON memory_entries(revalidate_after_ms) WHERE revalidate_after_ms IS NOT NULL;

-- Evidence rows bind an entry to checkable artifacts. Digest evidence is
-- content-addressed: a row only counts as verified while the digest is
-- registered in `objects` and the stored bytes still hash to it.
CREATE TABLE memory_evidence (
  id TEXT PRIMARY KEY,
  entry_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('deliverable','object','test','code','document','review','experiment','user_confirmation','event')),
  digest TEXT CHECK(digest IS NULL OR length(digest)=64),
  deliverable_id TEXT REFERENCES deliverables(id),
  event_seq INTEGER,
  uri TEXT,
  note TEXT NOT NULL DEFAULT '',
  -- Who produced the evidence (member id, "user", tool label); used for the
  -- independence check on confirm.
  origin TEXT NOT NULL DEFAULT '',
  verified INTEGER NOT NULL DEFAULT 0 CHECK(verified IN (0,1)),
  created_at_ms INTEGER NOT NULL
);
CREATE INDEX memory_evidence_by_entry ON memory_evidence(entry_id);
CREATE INDEX memory_evidence_by_digest ON memory_evidence(digest) WHERE digest IS NOT NULL;

-- Declared dependencies between entries. Invalidating a dependency marks live
-- dependents stale until they are revalidated.
CREATE TABLE memory_dependencies (
  entry_id TEXT NOT NULL REFERENCES memory_entries(id) ON DELETE CASCADE,
  depends_on_id TEXT NOT NULL REFERENCES memory_entries(id),
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY (entry_id, depends_on_id)
);
CREATE INDEX memory_dependencies_by_dep ON memory_dependencies(depends_on_id);
