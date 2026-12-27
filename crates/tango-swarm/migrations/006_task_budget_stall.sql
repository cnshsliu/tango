-- Task-level hard budgets and progress-stall detection metadata.

ALTER TABLE tasks ADD COLUMN budget_cny REAL NOT NULL DEFAULT 0 CHECK(budget_cny >= 0);
ALTER TABLE tasks ADD COLUMN spent_cny REAL NOT NULL DEFAULT 0 CHECK(spent_cny >= 0);
ALTER TABLE task_leases ADD COLUMN last_progress_at_ms INTEGER;
ALTER TABLE task_leases ADD COLUMN stalled_notified_at_ms INTEGER;
ALTER TABLE task_leases ADD COLUMN stalled_escalated_at_ms INTEGER;
