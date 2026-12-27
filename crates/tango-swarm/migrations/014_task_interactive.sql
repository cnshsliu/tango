-- User-interactive tasks get dispatch priority over background Swarm work under contention.
ALTER TABLE tasks ADD COLUMN interactive INTEGER NOT NULL DEFAULT 0;
