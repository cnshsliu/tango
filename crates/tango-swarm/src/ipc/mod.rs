//! Local IPC transport layer.
//!
//! `protocol.rs` defines the wire frames and JSONL framing helpers. The
//! platform-specific listener/connector implementations (`unix`, `windows`,
//! `unsupported`) are added in Task 5; this module is reserved for them.
