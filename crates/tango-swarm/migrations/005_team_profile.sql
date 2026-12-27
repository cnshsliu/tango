-- Long-term team linkage on Swarms for retrospective/profile learning.

ALTER TABLE swarms ADD COLUMN team_id TEXT;
ALTER TABLE swarms ADD COLUMN team_profile_version INTEGER;
CREATE INDEX swarms_by_team ON swarms(team_id, state);
