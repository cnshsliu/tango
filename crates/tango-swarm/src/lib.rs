//! Tango Swarm M0 runtime library.
//!
//! The crate owns the local Runtime process (`tango-swarm-runtime`) and the
//! shared protocol, storage, and lifecycle primitives used by its clients.

pub mod archive;
pub mod backup;
pub mod broker;
pub mod cli;
pub mod client;
pub mod collab;
pub mod config;
pub mod dashboard;
pub mod delivery;
pub mod engine;
pub mod events;
pub mod ipc;
pub mod lifecycle;
pub mod memory;
pub mod model_proxy;
pub mod objects;
pub mod paths;
pub mod profiles;
pub mod protocol;
pub mod remote;
mod reports;
pub mod restore;
pub mod retrospective;
pub mod sandbox;
#[cfg(windows)]
pub mod sandbox_win;
pub mod secrets;
pub mod server;
pub mod store;
pub mod supervisor;
pub mod task_workspace;
pub mod templates;
pub mod upgrade;
pub mod util;
#[cfg(windows)]
pub mod win_acl;

pub use config::ConfigError;
pub use store::{Store, StoreError};
