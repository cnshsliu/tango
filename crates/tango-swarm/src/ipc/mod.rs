//! Local IPC transport layer.
//!
//! `protocol.rs` defines the wire frames and JSONL framing helpers. This
//! module provides the platform listener/connector implementations:
//! Unix domain sockets on Unix and named pipes on Windows.

use std::fmt;
use std::io;
use std::time::Duration;

#[cfg(unix)]
pub mod unix;
#[cfg(not(any(unix, windows)))]
pub mod unsupported;
#[cfg(windows)]
pub mod windows;

#[derive(Debug)]
pub enum TransportError {
    Io(io::Error),
    Unsupported(String),
}

pub type TransportResult<T> = Result<T, TransportError>;

impl TransportError {
    pub fn unsupported(message: impl Into<String>) -> Self {
        TransportError::Unsupported(message.into())
    }

    /// True when the error reports a bounded read/write timeout rather than a
    /// terminal transport failure.
    pub fn is_timeout(&self) -> bool {
        match self {
            TransportError::Io(e) => is_timeout_error(e),
            TransportError::Unsupported(_) => false,
        }
    }

    pub fn into_io(self) -> Option<io::Error> {
        match self {
            TransportError::Io(e) => Some(e),
            TransportError::Unsupported(_) => None,
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Io(e) => write!(f, "transport i/o error: {e}"),
            TransportError::Unsupported(message) => write!(f, "unsupported transport: {message}"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TransportError::Io(e) => Some(e),
            TransportError::Unsupported(_) => None,
        }
    }
}

impl From<io::Error> for TransportError {
    fn from(error: io::Error) -> Self {
        TransportError::Io(error)
    }
}

/// Classifies the platform read/write timeout error kinds. Unix sockets report
/// `WouldBlock`; Windows named pipes report `TimedOut`.
pub fn is_timeout_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

#[cfg(unix)]
pub use unix::{connect, PlatformListener, PlatformStream};
#[cfg(not(any(unix, windows)))]
pub use unsupported::{connect, PlatformListener, PlatformStream};
#[cfg(windows)]
pub use windows::{connect, PlatformListener, PlatformStream};

/// Default write timeout applied to accepted and connected streams so a
/// stalled peer cannot block a writer forever.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
