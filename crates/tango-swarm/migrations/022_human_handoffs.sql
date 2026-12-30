-- A non-expiring owner hold, never a worker credential. History survives redispatch.
CREATE TABLE human_handoffs (
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  version INTEGER NOT NULL,
  package_json TEXT NOT NULL,
  started_at_ms INTEGER NOT NULL,
  outcome TEXT CHECK(outcome IN ('review','partial','plan','abandon')),
  note TEXT,
  ended_at_ms INTEGER,
  PRIMARY KEY(task_id,version)
);
CREATE UNIQUE INDEX human_one_active ON human_handoffs(task_id) WHERE ended_at_ms IS NULL;
-- Fail closed even for alternate dispatch paths (budget changes, recovery, remote).
CREATE TRIGGER human_hold BEFORE UPDATE OF status ON tasks
WHEN NEW.status NOT IN ('paused','cancelled') AND EXISTS(
 SELECT 1 FROM human_handoffs WHERE task_id=NEW.id AND ended_at_ms IS NULL)
BEGIN SELECT RAISE(ABORT,'human owns workspace'); END;
CREATE TRIGGER human_no_writer BEFORE INSERT ON task_writers
WHEN EXISTS(SELECT 1 FROM human_handoffs WHERE task_id=NEW.task_id AND ended_at_ms IS NULL)
BEGIN SELECT RAISE(ABORT,'human owns workspace'); END;
CREATE TRIGGER human_no_lease BEFORE INSERT ON task_leases
WHEN EXISTS(SELECT 1 FROM human_handoffs WHERE task_id=NEW.task_id AND ended_at_ms IS NULL)
BEGIN SELECT RAISE(ABORT,'human owns workspace'); END;
