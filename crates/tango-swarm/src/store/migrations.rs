//! Compiled-in schema migrations and their checksums.

use sha2::{Digest, Sha256};

use crate::paths::hex;

/// One ordered, immutable schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_init",
        sql: include_str!("../../migrations/001_init.sql"),
    },
    Migration {
        version: 2,
        name: "002_swarm",
        sql: include_str!("../../migrations/002_swarm.sql"),
    },
    Migration {
        version: 3,
        name: "003_delivery",
        sql: include_str!("../../migrations/003_delivery.sql"),
    },
    Migration {
        version: 4,
        name: "004_delegation",
        sql: include_str!("../../migrations/004_delegation.sql"),
    },
    Migration {
        version: 5,
        name: "005_team_profile",
        sql: include_str!("../../migrations/005_team_profile.sql"),
    },
    Migration {
        version: 6,
        name: "006_task_budget_stall",
        sql: include_str!("../../migrations/006_task_budget_stall.sql"),
    },
    Migration {
        version: 7,
        name: "007_member_sessions",
        sql: include_str!("../../migrations/007_member_sessions.sql"),
    },
    Migration {
        version: 8,
        name: "008_cooperative_pause",
        sql: include_str!("../../migrations/008_cooperative_pause.sql"),
    },
    Migration {
        version: 9,
        name: "009_hierarchical_spend",
        sql: include_str!("../../migrations/009_hierarchical_spend.sql"),
    },
    Migration {
        version: 10,
        name: "010_writers",
        sql: include_str!("../../migrations/010_writers.sql"),
    },
    Migration {
        version: 11,
        name: "011_lease_epoch",
        sql: include_str!("../../migrations/011_lease_epoch.sql"),
    },
    Migration {
        version: 12,
        name: "012_task_requirements",
        sql: include_str!("../../migrations/012_task_requirements.sql"),
    },
    Migration {
        version: 13,
        name: "013_task_cooperative_pause",
        sql: include_str!("../../migrations/013_task_cooperative_pause.sql"),
    },
    Migration {
        version: 14,
        name: "014_task_interactive",
        sql: include_str!("../../migrations/014_task_interactive.sql"),
    },
    Migration {
        version: 15,
        name: "015_general_work",
        sql: include_str!("../../migrations/015_general_work.sql"),
    },
    Migration {
        version: 16,
        name: "016_memory",
        sql: include_str!("../../migrations/016_memory.sql"),
    },
    Migration {
        version: 17,
        name: "017_remote",
        sql: include_str!("../../migrations/017_remote.sql"),
    },
    Migration {
        version: 18,
        name: "018_local_resource_quota",
        sql: include_str!("../../migrations/018_local_resource_quota.sql"),
    },
    Migration {
        version: 19,
        name: "019_swarm_action_auth",
        sql: include_str!("../../migrations/019_swarm_action_auth.sql"),
    },
    Migration {
        version: 20,
        name: "020_deliverable_idempotency",
        sql: include_str!("../../migrations/020_deliverable_idempotency.sql"),
    },
    Migration {
        version: 21,
        name: "021_task_interrupts",
        sql: include_str!("../../migrations/021_task_interrupts.sql"),
    },
    Migration {
        version: 22,
        name: "022_human_handoffs",
        sql: include_str!("../../migrations/022_human_handoffs.sql"),
    },
    Migration {
        version: 23,
        name: "023_discussions",
        sql: include_str!("../../migrations/023_discussions.sql"),
    },
];

pub const SCHEMA_VERSION_LATEST: i64 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// SHA-256 of the migration SQL text, lowercase hex.
pub fn checksum(sql: &str) -> String {
    hex(&Sha256::digest(sql.as_bytes()))
}
