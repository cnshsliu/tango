-- Track direct spend separately from hierarchical Swarm spend rollups. resource_usage remains the
-- single actual-charge ledger; `spent_cny` is the budget-enforcement rollup for this node+descendants.

ALTER TABLE swarms ADD COLUMN direct_spent_cny REAL NOT NULL DEFAULT 0 CHECK(direct_spent_cny >= 0);
UPDATE swarms
SET direct_spent_cny = COALESCE((
  SELECT SUM(ru.amount) FROM resource_usage ru WHERE ru.swarm_id=swarms.id
), 0);
WITH RECURSIVE descendants(ancestor_id, descendant_id) AS (
  SELECT parent_swarm_id, id FROM swarms WHERE parent_swarm_id IS NOT NULL
  UNION ALL
  SELECT d.ancestor_id, child.id
  FROM descendants d JOIN swarms child ON child.parent_swarm_id=d.descendant_id
)
UPDATE swarms AS parent
SET spent_cny = parent.direct_spent_cny + COALESCE((
  SELECT SUM(child.direct_spent_cny)
  FROM descendants d JOIN swarms child ON child.id=d.descendant_id
  WHERE d.ancestor_id=parent.id
), 0);
