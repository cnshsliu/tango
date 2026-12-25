//! Tango Swarm M0 runtime library.
//!
//! The crate owns the local Runtime process (`tango-swarm-runtime`) and the
//! shared protocol, storage, and lifecycle primitives used by its clients.

pub mod cli;
pub mod config;
pub mod events;
pub mod ipc;
pub mod objects;
pub mod paths;
pub mod protocol;
pub mod store;
pub mod util;
#[cfg(windows)]
pub mod win_acl;

pub use config::ConfigError;
pub use store::{Store, StoreError};
