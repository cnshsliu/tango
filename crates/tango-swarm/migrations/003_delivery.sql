-- M2 delivery: project/worktree context on swarms for Git-backed tasks.

ALTER TABLE swarms ADD COLUMN project_root TEXT;
ALTER TABLE swarms ADD COLUMN base_ref TEXT;
