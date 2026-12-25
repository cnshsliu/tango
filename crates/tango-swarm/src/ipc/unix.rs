//! Unix domain socket transport.

use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use std::os::unix::net::{UnixListener, UnixStream};

use crate::ipc::{TransportError, TransportResult, DEFAULT_WRITE_TIMEOUT};
use crate::paths::Endpoint;

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(5);
const ACCEPT_POLL_WINDOW: Duration = Duration::from_millis(50);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(10);

pub struct PlatformListener {
    listener: UnixListener,
    path: PathBuf,
    endpoint: String,
    dev: u64,
    ino: u64,
}

impl PlatformListener {
    pub fn bind(endpoint: &Endpoint) -> TransportResult<Self> {
        let path = match endpoint {
            Endpoint::Unix(path) => path.clone(),
            other => {
                return Err(TransportError::Unsupported(format!(
                    "unix transport cannot bind non-unix endpoint {}",
                    other.as_str()
                )))
            }
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        // UnixListener::bind fails with EADDRINUSE for both a live socket and a
        // stale socket file left behind by a crashed runtime.
        let listener = UnixListener::bind(&path)?;
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&path);
            return Err(error.into());
        }
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = std::fs::remove_file(&path);
            return Err(error.into());
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error.into());
            }
        };
        Ok(Self {
            listener,
            path,
            endpoint: endpoint.as_str(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        })
    }

    /// Polls briefly for a pending connection and returns `Ok(None)` when none
    /// arrived, so the server loop can check shutdown state between calls.
    pub fn accept(&self) -> TransportResult<Option<PlatformStream>> {
        let deadline = Instant::now() + ACCEPT_POLL_WINDOW;
        loop {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    stream.set_nonblocking(false)?;
                    stream.set_write_timeout(Some(DEFAULT_WRITE_TIMEOUT))?;
                    return Ok(Some(PlatformStream { inner: stream }));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(ACCEPT_POLL_INTERVAL);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }
}

impl Drop for PlatformListener {
    fn drop(&mut self) {
        // Only unlink the socket if the path still refers to the inode this
        // listener created; never remove another instance's socket.
        if let Ok(metadata) = std::fs::symlink_metadata(&self.path) {
            if metadata.dev() == self.dev && metadata.ino() == self.ino {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

pub fn connect(endpoint: &Endpoint, timeout: Duration) -> TransportResult<PlatformStream> {
    let path = match endpoint {
        Endpoint::Unix(path) => path,
        other => {
            return Err(TransportError::Unsupported(format!(
                "unix transport cannot connect to non-unix endpoint {}",
                other.as_str()
            )))
        }
    };
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => {
                stream.set_write_timeout(Some(DEFAULT_WRITE_TIMEOUT))?;
                return Ok(PlatformStream { inner: stream });
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                let now = Instant::now();
                if now >= deadline {
                    return Err(error.into());
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(CONNECT_RETRY_INTERVAL.min(remaining));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

pub struct PlatformStream {
    inner: UnixStream,
}

impl std::fmt::Debug for PlatformStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformStream").finish_non_exhaustive()
    }
}

impl PlatformStream {
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }

    /// Shuts down both directions of the socket, unblocking any pending read
    /// or write on this stream or its clones.
    pub fn shutdown(&mut self) -> io::Result<()> {
        self.inner.shutdown(std::net::Shutdown::Both)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        self.inner.try_clone().map(|inner| Self { inner })
    }
}

impl Read for PlatformStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for PlatformStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[allow(dead_code)]
fn assert_stream_send() {
    fn assert_send<T: Send>() {}
    assert_send::<PlatformStream>();
}
