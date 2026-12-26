-- Runtime epoch fencing: leases are only valid within the Runtime boot (and
-- upgrade generation) that granted them. Startup bumps runtime_meta.lease_epoch
-- and revokes prior active leases so pre-restart workers cannot keep writing.
ALTER TABLE task_leases ADD COLUMN runtime_epoch INTEGER NOT NULL DEFAULT 0;
