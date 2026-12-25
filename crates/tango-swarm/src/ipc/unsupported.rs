//! Fallback transport for platforms that are neither Unix nor Windows.

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::ipc::{TransportError, TransportResult};
use crate::paths::Endpoint;

fn unsupported<T>() -> TransportResult<T> {
    Err(TransportError::Unsupported(
        "local IPC transport is not implemented on this platform".into(),
    ))
}

fn unsupported_io(operation: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{operation} is not supported on this platform"),
    )
}

pub struct PlatformListener {
    endpoint: String,
}

impl PlatformListener {
    pub fn bind(endpoint: &Endpoint) -> TransportResult<Self> {
        let _ = endpoint;
        unsupported()
    }

    pub fn accept(&self) -> TransportResult<Option<PlatformStream>> {
        unsupported()
    }

    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }
}

pub struct PlatformStream;

impl std::fmt::Debug for PlatformStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformStream").finish()
    }
}

impl PlatformStream {
    pub fn set_read_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
        Err(unsupported_io("set_read_timeout"))
    }

    pub fn set_write_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
        Err(unsupported_io("set_write_timeout"))
    }

    pub fn shutdown(&mut self) -> io::Result<()> {
        Err(unsupported_io("shutdown"))
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Err(unsupported_io("try_clone"))
    }
}

impl Read for PlatformStream {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(unsupported_io("read"))
    }
}

impl Write for PlatformStream {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(unsupported_io("write"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(unsupported_io("flush"))
    }
}

pub fn connect(_endpoint: &Endpoint, _timeout: Duration) -> TransportResult<PlatformStream> {
    unsupported()
}
