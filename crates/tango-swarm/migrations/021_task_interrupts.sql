-- One owner interruption per task. The original lease pins the member and
-- attempt (including the general-work workspace) until fenced redispatch.
CREATE TABLE task_interrupts (
  task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
  lease_id TEXT NOT NULL REFERENCES task_leases(lease_id),
  message_id TEXT REFERENCES messages(id),
  resume INTEGER NOT NULL CHECK(resume IN (0,1))
);
