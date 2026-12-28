-- 039 local resource ledger: per-task CPU/RAM/GPU demand plus runtime quotas
-- for this host. The local scheduler may never hand out more task slots than
-- these quotas (reserved by active leases) allow; 0 means unlimited, matching
-- the concurrency-cap semantics of global_max_concurrency in runtime_meta.
--
-- Quota ceilings live in runtime_meta (local_cpu_quota / local_memory_mb_quota
-- / local_gpu_quota); per-task demand lives on tasks so every existing task
-- creator (task.create, swarm.plan, delegation rework) keeps its defaults and
-- compatibility. Registered as schema version 18.
ALTER TABLE tasks ADD COLUMN cpu INTEGER NOT NULL DEFAULT 1 CHECK(cpu >= 0);
ALTER TABLE tasks ADD COLUMN memory_mb INTEGER NOT NULL DEFAULT 0 CHECK(memory_mb >= 0);
ALTER TABLE tasks ADD COLUMN gpu INTEGER NOT NULL DEFAULT 0 CHECK(gpu >= 0);