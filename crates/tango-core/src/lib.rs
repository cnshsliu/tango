//! Tango core, Rust port. M1: the leaf modules only — pure functions and filesystem/env
//! helpers with no dependency on the agent loop. Semantics mirror `src/core/*.ts` 1:1;
//! the parity harness (parity/) guards the serve-visible behaviour once later milestones land.
pub mod agent;
pub mod anthropic;
pub mod bash_brief;
pub mod bgresults;
pub mod bgtask;
pub mod background;
pub mod budget;
pub mod cache_health;
pub mod cleanup;
pub mod cli;
pub mod collab;
pub mod config;
pub mod context;
pub mod cost;
pub mod diagnostics;
pub mod doctor;
pub mod env_file;
pub mod fs_retry;
pub mod gateways;
pub mod git_snapshot;
pub mod grok_auth;
pub mod hooks;
pub mod host;
pub mod hygiene;
pub mod jsstr;
pub mod liveness;
pub mod lsp;
pub mod markers;
pub mod lspfmt;
pub mod mcp;
pub mod mcp_remote;
pub mod misc;
pub mod model_key;
pub mod modelutil;
pub mod net;
pub mod office;
pub mod openai;
pub mod paths;
pub mod permissions;
pub mod processes;
pub mod project_config;
pub mod reasoning;
pub mod redact;
pub mod restart;
pub mod registry;
pub mod remote_presets;
pub mod scheduler;
pub mod serve;
pub mod session;
pub mod session_cli;
pub mod session_index;
pub mod session_lock;
pub mod session_search;
pub mod shell;
pub mod skills;
pub mod spin;
pub mod swarm_model_stdio;
pub mod task;
pub mod thinktag;
pub mod tool_brief;
pub mod toolbox;
pub mod tools;
pub mod transport;
pub mod types;
mod turn_scope;
pub mod waitguard;
pub mod webfetch;
pub mod websearch;
pub mod worktrees;

/// Tests that mutate process env (TANGO_HOME etc.) must not run concurrently.
#[cfg(test)]
pub static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Lock [`ENV_MUTEX`] without letting one test's panic poison the rest: the lock only
/// serialises env mutation, and a panicked holder has already left its mutations behind —
/// the next test still takes its place in line instead of failing on a PoisonError.
#[cfg(test)]
pub fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
}
