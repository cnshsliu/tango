//! Tango core, Rust port. M1: the leaf modules only — pure functions and filesystem/env
//! helpers with no dependency on the agent loop. Semantics mirror `src/core/*.ts` 1:1;
//! the parity harness (parity/) guards the serve-visible behaviour once later milestones land.
pub mod bash_brief;
pub mod config;
pub mod env_file;
pub mod fs_retry;
pub mod liveness;
pub mod paths;
pub mod hooks;
pub mod shell;
pub mod permissions;
pub mod session;
pub mod types;

/// Tests that mutate process env (TANGO_HOME etc.) must not run concurrently.
#[cfg(test)]
pub static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
