-- Task dispatch eligibility requirements for directory/tool grants.
ALTER TABLE tasks ADD COLUMN required_dirs_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN required_tools_json TEXT NOT NULL DEFAULT '[]';
