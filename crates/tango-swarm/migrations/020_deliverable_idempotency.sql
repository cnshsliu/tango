ALTER TABLE deliverables ADD COLUMN idempotency_key TEXT;
CREATE UNIQUE INDEX deliverables_by_idempotency
  ON deliverables(task_id, idempotency_key)
  WHERE idempotency_key IS NOT NULL;
