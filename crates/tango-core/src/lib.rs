//! Tango core, Rust port. M1: the leaf modules only — pure functions and filesystem/env
//! helpers with no dependency on the agent loop. Semantics mirror `src/core/*.ts` 1:1;
//! the parity harness (parity/) guards the serve-visible behaviour once later milestones land.
pub mod agent;
pub mod anthropic;
pub mod bash_brief;
pub mod bgtask;
pub mod collab;
pub mod context;
pub mod config;
pub mod diagnostics;
pub mod doctor;
pub mod cost;
pub mod env_file;
pub mod fs_retry;
pub mod liveness;
pub mod openai;
pub mod paths;
pub mod processes;
pub mod project_config;
pub mod reasoning;
pub mod redact;
pub mod registry;
pub mod remote_presets;
pub mod gateways;
pub mod git_snapshot;
pub mod hooks;
pub mod host;
pub mod hygiene;
pub mod jsstr;
pub mod shell;
pub mod skills;
pub mod toolbox;
pub mod tools;
pub mod transport;
pub mod permissions;
pub mod webfetch;
pub mod websearch;
pub mod worktrees;
pub mod lsp;
pub mod lspfmt;
pub mod net;
pub mod mcp;
pub mod mcp_remote;
pub mod misc;
pub mod modelutil;
pub mod office;
pub mod scheduler;
pub mod task;
pub mod cli;
pub mod serve;
pub mod session;
pub mod session_lock;
pub mod session_search;
pub mod types;

/// Tests that mutate process env (TANGO_HOME etc.) must not run concurrently.
#[cfg(test)]
pub static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
