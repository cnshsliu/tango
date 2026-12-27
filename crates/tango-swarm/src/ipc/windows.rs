//! Windows named pipe transport.
//!
//! The listener owns one overlapped pipe instance at a time. `accept` waits at
//! most 50 ms for a pending `ConnectNamedPipe` and returns `Ok(None)` otherwise,
//! keeping the pending overlapped operation for the next call. After accepting
//! a client the listener immediately creates the next pipe instance so the
//! endpoint remains live (and a second `bind` still fails) until the listener
//! is dropped.
//!
//! Stream reads and writes use `ReadFile`/`WriteFile` with `OVERLAPPED` plus a
//! manual-reset event, bounded by the per-stream timeouts. `shutdown` sets a
//! shared closed flag and calls `CancelIoEx`; blocked operations on a clone
//! observe the flag between wait slices and cancel their own pending I/O.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, DUPLICATE_SAME_ACCESS, ERROR_BROKEN_PIPE,
    ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NOT_FOUND, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    FALSE, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, TRUE, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, SetNamedPipeHandleState, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, ResetEvent, WaitForSingleObject,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::ipc::{TransportError, TransportResult, DEFAULT_WRITE_TIMEOUT};
use crate::paths::Endpoint;

const PIPE_BUFFER_SIZE: u32 = 64 * 1024;
const ACCEPT_POLL: Duration = Duration::from_millis(50);
const CONNECT_RETRY: Duration = Duration::from_millis(10);
const WAIT_SLICE_MS: u32 = 100;

struct OwnedHandle(HANDLE);

// Kernel handles are safe to move between threads; access through
// PlatformListener is serialized by its mutex.
unsafe impl Send for OwnedHandle {}

impl OwnedHandle {
    fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn create_event() -> io::Result<OwnedHandle> {
    let handle = unsafe { CreateEventW(std::ptr::null(), TRUE, FALSE, std::ptr::null()) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(OwnedHandle::new(handle))
    }
}

fn to_wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pipe_name(endpoint: &Endpoint) -> TransportResult<&str> {
    match endpoint {
        Endpoint::NamedPipe(name) => {
            const PREFIX: &str = r"\\.\pipe\";
            if name.starts_with(PREFIX) && name.len() > PREFIX.len() {
                Ok(name)
            } else {
                Err(TransportError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "named pipe endpoint must start with \\\\.\\pipe\\",
                )))
            }
        }
        other => Err(TransportError::Unsupported(format!(
            "windows transport cannot use non-pipe endpoint {}",
            other.as_str()
        ))),
    }
}

fn create_pipe(name_wide: &[u16], first_instance: bool) -> io::Result<OwnedHandle> {
    let security = crate::win_acl::current_user_only_security_attributes()?;
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let handle = unsafe {
        CreateNamedPipeW(
            name_wide.as_ptr(),
            open_mode,
            pipe_mode,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_SIZE,
            PIPE_BUFFER_SIZE,
            0,
            security.as_ptr(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle::new(handle))
}

fn duration_to_ms(duration: Duration) -> u32 {
    let millis = duration.as_millis();
    if millis == 0 {
        0
    } else {
        millis.min(u32::MAX as u128) as u32
    }
}

struct PipeInstance {
    handle: OwnedHandle,
    event: OwnedHandle,
    overlapped: Box<OVERLAPPED>,
    connect_started: bool,
}

// Access to a PipeInstance is serialized by the listener mutex.
unsafe impl Send for PipeInstance {}

impl PipeInstance {
    fn new(name_wide: &[u16], first_instance: bool) -> io::Result<Self> {
        let handle = create_pipe(name_wide, first_instance)?;
        let event = create_event()?;
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        overlapped.hEvent = event.raw();
        Ok(Self {
            handle,
            event,
            overlapped,
            connect_started: false,
        })
    }

    /// Returns `Ok(true)` when a client has connected, `Ok(false)` when the
    /// bounded wait expired with the connect still pending.
    fn poll_connect(&mut self, wait: Duration) -> io::Result<bool> {
        if !self.connect_started {
            let ok = unsafe {
                ConnectNamedPipe(
                    self.handle.raw(),
                    self.overlapped.as_mut() as *mut OVERLAPPED,
                )
            };
            if ok != 0 {
                return Ok(true);
            }
            let code = unsafe { GetLastError() };
            match code {
                ERROR_PIPE_CONNECTED => return Ok(true),
                ERROR_IO_PENDING => {
                    self.connect_started = true;
                }
                _ => return Err(io::Error::from_raw_os_error(code as i32)),
            }
        }

        let status = unsafe { WaitForSingleObject(self.event.raw(), duration_to_ms(wait)) };
        match status {
            WAIT_OBJECT_0 => {
                let mut transferred: u32 = 0;
                let ok = unsafe {
                    GetOverlappedResult(
                        self.handle.raw(),
                        self.overlapped.as_ref(),
                        &mut transferred,
                        FALSE,
                    )
                };
                self.connect_started = false;
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(true)
            }
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            other => Err(io::Error::new(
                io::ErrorKind::Other,
                format!("unexpected wait status while accepting a pipe client: {other}"),
            )),
        }
    }

    fn into_handle(self) -> OwnedHandle {
        let Self { handle, .. } = self;
        handle
    }
}

pub struct PlatformListener {
    endpoint: String,
    name_wide: Vec<u16>,
    state: Mutex<Option<PipeInstance>>,
}

impl PlatformListener {
    pub fn bind(endpoint: &Endpoint) -> TransportResult<Self> {
        let name = pipe_name(endpoint)?.to_string();
        let name_wide = to_wide(&name);
        let instance = PipeInstance::new(&name_wide, true)?;
        Ok(Self {
            endpoint: endpoint.as_str(),
            name_wide,
            state: Mutex::new(Some(instance)),
        })
    }

    pub fn accept(&self) -> TransportResult<Option<PlatformStream>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| TransportError::Io(io::Error::other("listener state poisoned")))?;
        if guard.is_none() {
            *guard = Some(PipeInstance::new(&self.name_wide, false)?);
        }
        let connected = match guard.as_mut() {
            Some(instance) => match instance.poll_connect(ACCEPT_POLL) {
                Ok(connected) => connected,
                Err(error) => {
                    *guard = None;
                    return Err(error.into());
                }
            },
            None => false,
        };
        if !connected {
            return Ok(None);
        }
        let instance = guard.take().ok_or_else(|| {
            TransportError::Io(io::Error::other("missing connected pipe instance"))
        })?;
        // Keep one pipe instance alive at all times so a second bind keeps
        // failing with FILE_FLAG_FIRST_PIPE_INSTANCE while this listener lives.
        *guard = Some(PipeInstance::new(&self.name_wide, false)?);
        let handle = instance.into_handle();
        let stream = PlatformStream::from_handle(handle)?;
        Ok(Some(stream))
    }

    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }
}

impl Drop for PlatformListener {
    fn drop(&mut self) {
        let instance = match self.state.get_mut() {
            Ok(guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(instance) = instance {
            if instance.connect_started {
                unsafe {
                    CancelIoEx(instance.handle.raw(), instance.overlapped.as_ref());
                    let mut transferred: u32 = 0;
                    GetOverlappedResult(
                        instance.handle.raw(),
                        instance.overlapped.as_ref(),
                        &mut transferred,
                        TRUE,
                    );
                }
            }
            // Dropping `instance` closes the event and pipe handles.
        }
    }
}

struct Timeouts {
    read: Option<Duration>,
    write: Option<Duration>,
}

struct StreamState {
    timeouts: Mutex<Timeouts>,
    closed: AtomicBool,
}

pub struct PlatformStream {
    handle: OwnedHandle,
    event: OwnedHandle,
    shared: Arc<StreamState>,
}

impl std::fmt::Debug for PlatformStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformStream")
            .field("closed", &self.shared.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl PlatformStream {
    fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
        let event = create_event()?;
        let shared = Arc::new(StreamState {
            timeouts: Mutex::new(Timeouts {
                read: None,
                write: Some(DEFAULT_WRITE_TIMEOUT),
            }),
            closed: AtomicBool::new(false),
        });
        Ok(Self {
            handle,
            event,
            shared,
        })
    }

    fn timeout(&self, is_write: bool) -> Option<Duration> {
        let timeouts = self
            .shared
            .timeouts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if is_write {
            timeouts.write
        } else {
            timeouts.read
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        let mut timeouts = self
            .shared
            .timeouts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        timeouts.read = timeout;
        Ok(())
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        let mut timeouts = self
            .shared
            .timeouts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        timeouts.write = timeout;
        Ok(())
    }

    pub fn shutdown(&mut self) -> io::Result<()> {
        self.shared.closed.store(true, Ordering::SeqCst);
        let ok = unsafe { CancelIoEx(self.handle.raw(), std::ptr::null()) };
        if ok != 0 {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        let process = unsafe { GetCurrentProcess() };
        let mut duplicate: HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                process,
                self.handle.raw(),
                process,
                &mut duplicate,
                0,
                FALSE,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::new(duplicate);
        let event = create_event()?;
        Ok(Self {
            handle,
            event,
            shared: Arc::clone(&self.shared),
        })
    }

    fn cancel_and_reap(&self, overlapped: &OVERLAPPED) {
        unsafe {
            CancelIoEx(self.handle.raw(), overlapped);
        }
        let mut transferred: u32 = 0;
        unsafe {
            GetOverlappedResult(self.handle.raw(), overlapped, &mut transferred, TRUE);
        }
    }

    fn overlapped_io(&mut self, is_write: bool, ptr: *mut u8, len: usize) -> io::Result<usize> {
        if len == 0 {
            return Ok(0);
        }
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(closed_error());
        }
        let len = len.min(u32::MAX as usize) as u32;
        let timeout = self.timeout(is_write);

        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event.raw();
        unsafe {
            ResetEvent(self.event.raw());
        }

        let started = unsafe {
            if is_write {
                WriteFile(
                    self.handle.raw(),
                    ptr as *const u8,
                    len,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            } else {
                ReadFile(
                    self.handle.raw(),
                    ptr,
                    len,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            }
        };

        if started == 0 {
            let code = unsafe { GetLastError() };
            if code != ERROR_IO_PENDING {
                return classify_io_error(
                    code,
                    is_write,
                    self.shared.closed.load(Ordering::SeqCst),
                );
            }

            let deadline = timeout.map(|duration| Instant::now() + duration);
            loop {
                if self.shared.closed.load(Ordering::SeqCst) {
                    self.cancel_and_reap(&overlapped);
                    return Err(closed_error());
                }
                let wait_ms = match deadline {
                    None => WAIT_SLICE_MS,
                    Some(deadline) => {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            0
                        } else {
                            let ms = remaining.as_millis();
                            if ms == 0 {
                                1
                            } else {
                                ms.min(WAIT_SLICE_MS as u128) as u32
                            }
                        }
                    }
                };
                let status = unsafe { WaitForSingleObject(self.event.raw(), wait_ms) };
                match status {
                    WAIT_OBJECT_0 => break,
                    WAIT_TIMEOUT => {
                        if let Some(deadline) = deadline {
                            if Instant::now() >= deadline {
                                self.cancel_and_reap(&overlapped);
                                return Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "pipe operation timed out",
                                ));
                            }
                        }
                    }
                    WAIT_FAILED => {
                        let error = io::Error::last_os_error();
                        self.cancel_and_reap(&overlapped);
                        return Err(error);
                    }
                    other => {
                        self.cancel_and_reap(&overlapped);
                        return Err(io::Error::new(
                            io::ErrorKind::Other,
                            format!("unexpected wait status during pipe I/O: {other}"),
                        ));
                    }
                }
            }
        }

        let mut transferred: u32 = 0;
        let ok =
            unsafe { GetOverlappedResult(self.handle.raw(), &overlapped, &mut transferred, TRUE) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return classify_io_error(code, is_write, self.shared.closed.load(Ordering::SeqCst));
        }
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(closed_error());
        }
        Ok(transferred as usize)
    }
}

impl Drop for PlatformStream {
    fn drop(&mut self) {
        unsafe {
            CancelIoEx(self.handle.raw(), std::ptr::null());
        }
        // OwnedHandle closes the handle and event.
    }
}

impl Read for PlatformStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.overlapped_io(false, buf.as_mut_ptr(), buf.len())
    }
}

impl Write for PlatformStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.overlapped_io(true, buf.as_ptr() as *mut u8, buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // `FlushFileBuffers` on a named pipe blocks until the peer has read all
        // queued data and cannot be cancelled through a duplicated handle, so
        // per-frame flush would let a stalled peer wedge the writer thread.
        // Overlapped `WriteFile` already enforces the write timeout and observes
        // the shared closed flag (unblocked by shutdown/CancelIoEx), and byte-
        // mode pipe data is visible to the reader as soon as the write completes.
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(closed_error());
        }
        Ok(())
    }
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "stream shut down")
}

fn classify_io_error(code: u32, is_write: bool, closed: bool) -> io::Result<usize> {
    if closed {
        return Err(closed_error());
    }
    if !is_write
        && matches!(
            code,
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
        )
    {
        return Ok(0);
    }
    if is_write
        && matches!(
            code,
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
        )
    {
        return Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "pipe peer disconnected",
        ));
    }
    if code == ERROR_OPERATION_ABORTED {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "pipe operation was cancelled",
        ));
    }
    Err(io::Error::from_raw_os_error(code as i32))
}

pub fn connect(endpoint: &Endpoint, timeout: Duration) -> TransportResult<PlatformStream> {
    let name = pipe_name(endpoint)?;
    let name_wide = to_wide(name);
    let deadline = Instant::now() + timeout;
    loop {
        let handle = unsafe {
            CreateFileW(
                name_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            let owned = OwnedHandle::new(handle);
            let read_mode = PIPE_READMODE_BYTE;
            let ok = unsafe {
                SetNamedPipeHandleState(owned.raw(), &read_mode, std::ptr::null(), std::ptr::null())
            };
            if ok == 0 {
                return Err(io::Error::last_os_error().into());
            }
            return Ok(PlatformStream::from_handle(owned)?);
        }
        let error = io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or(0) as u32;
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PIPE_BUSY {
            let now = Instant::now();
            if now >= deadline {
                return Err(error.into());
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(CONNECT_RETRY.min(remaining));
            continue;
        }
        return Err(error.into());
    }
}

#[allow(dead_code)]
fn assert_transport_send_sync() {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<PlatformStream>();
    assert_send_sync::<PlatformListener>();
}
