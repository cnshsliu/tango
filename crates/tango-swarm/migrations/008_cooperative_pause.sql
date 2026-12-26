-- Cooperative pause tracking (pause_requested grace window before forced safe pause).

ALTER TABLE swarms ADD COLUMN pause_requested_at_ms INTEGER;
ALTER TABLE swarms ADD COLUMN pause_deadline_at_ms INTEGER;
