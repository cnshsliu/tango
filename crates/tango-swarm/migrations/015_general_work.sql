-- Runtime-managed workspace identity per attempt, without implicit Git state.
ALTER TABLE tasks ADD COLUMN workspace_kind TEXT NOT NULL DEFAULT 'git' CHECK(workspace_kind IN ('git','general'));
CREATE TRIGGER general_task_default AFTER INSERT ON tasks
WHEN EXISTS(SELECT 1 FROM swarms WHERE id=NEW.swarm_id AND integration_branch IS NULL)
BEGIN
  UPDATE tasks SET workspace_kind='general' WHERE id=NEW.id;
END;
