//! Tango Swarm M0 runtime library.
//!
//! The crate owns the local Runtime process (`tango-swarm-runtime`) and the
//! shared protocol, storage, and lifecycle primitives used by its clients.

pub mod cli;
pub mod config;
pub mod paths;

pub use config::ConfigError;
