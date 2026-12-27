-- Per-task cooperative pause requested by goal changes; workers acknowledge via lease.pauseAck
-- without putting unrelated Swarm tasks/workers into pause_requested.
ALTER TABLE tasks ADD COLUMN pause_requested_at_ms INTEGER;
