//! Local IPC server: accept loop, connection limits, handshake, framing.
//!
//! Each connection has a reader (handshake + frame loop) and a writer thread
//! that serializes all outgoing frames through a bounded queue. The Engine
//! thread never blocks on a socket: it enqueues responses on the connection's
//! writer queue ([`ConnectionHandle`]).

use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::engine::{build_hello_ack, EngineHandle, EngineMsg};
use crate::ipc::{PlatformStream, DEFAULT_WRITE_TIMEOUT};
use crate::lifecycle::RuntimeLog;
use crate::protocol::{
    constant_time_eq, negotiate_version, read_frame, write_frame, ErrorCode, ErrorFrame, Frame,
    RpcError, ReadError, Response,
};

const WRITER_QUEUE_CAPACITY: usize = 256;
const ERROR_FRAME_ACK_TIMEOUT: Duration = Duration::from_secs(1);
const HELLO_ACK_TIMEOUT: Duration = Duration::from_secs(2);

enum WriterCmd {
    Frame(Frame),
    FrameAck(Frame, mpsc::Sender<bool>),
    Close,
}

/// The writing half of one connection plus its close flag.
pub struct ConnectionIo {
    id: u64,
    writer_tx: SyncSender<WriterCmd>,
    closed: Arc<AtomicBool>,
    shutdown_stream: Mutex<Option<PlatformStream>>,
}

impl std::fmt::Debug for ConnectionIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionIo")
            .field("id", &self.id)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl ConnectionIo {
    fn start(
        id: u64,
        writer_stream: PlatformStream,
        shutdown_stream: PlatformStream,
        max_frame_bytes: usize,
    ) -> std::io::Result<Arc<Self>> {
        let (writer_tx, writer_rx) = mpsc::sync_channel::<WriterCmd>(WRITER_QUEUE_CAPACITY);
        let closed = Arc::new(AtomicBool::new(false));
        let writer_closed = closed.clone();
        std::thread::Builder::new()
            .name(format!("swarm-conn-writer-{id}"))
            .spawn(move || writer_main(writer_stream, writer_rx, max_frame_bytes, writer_closed))?;
        Ok(Arc::new(Self {
            id,
            writer_tx,
            closed,
            shutdown_stream: Mutex::new(Some(shutdown_stream)),
        }))
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn try_enqueue(&self, cmd: WriterCmd) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        match self.writer_tx.try_send(cmd) {
            Ok(()) => true,
            Err(_) => {
                self.close();
                false
            }
        }
    }

    /// Queues a frame without blocking. Returns false when the connection is
    /// closed or the queue is full (the connection is then closed).
    pub fn send_frame(&self, frame: Frame) -> bool {
        self.try_enqueue(WriterCmd::Frame(frame))
    }

    /// Queues a frame and waits up to `timeout` until the writer thread has
    /// written and flushed it.
    pub fn send_frame_ack(&self, frame: Frame, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::channel();
        if !self.try_enqueue(WriterCmd::FrameAck(frame, ack_tx)) {
            return false;
        }
        matches!(ack_rx.recv_timeout(timeout), Ok(true))
    }

    /// Unblocks the reader and writer, drops pending writer commands, and
    /// shuts the stream down. Idempotent.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.writer_tx.try_send(WriterCmd::Close);
        let guard = self
            .shutdown_stream
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(stream) = guard.as_ref() {
            let mut clone = match stream.try_clone() {
                Ok(clone) => clone,
                Err(_) => return,
            };
            let _ = clone.shutdown();
        }
    }

    /// Asks the writer thread to flush already-queued frames (for example
    /// responses to requests accepted before drain) and then close the stream.
    /// Returns false when the connection was already closed or the command
    /// could not be queued (it is hard-closed in that case).
    pub fn begin_graceful_close(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            self.close();
            return false;
        }
        match self.writer_tx.try_send(WriterCmd::Close) {
            Ok(()) => true,
            Err(_) => {
                self.close();
                false
            }
        }
    }

    /// Waits until the writer thread finished the graceful close, hard-closing
    /// the stream if `deadline` passes first.
    pub fn wait_closed_until(&self, deadline: Instant) -> bool {
        while !self.closed.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                self.close();
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn test_io() -> Arc<Self> {
        let (writer_tx, rx) = mpsc::sync_channel::<WriterCmd>(16);
        std::thread::spawn(move || {
            while rx.recv().is_ok() {}
        });
        Arc::new(Self {
            id: 1,
            writer_tx,
            closed: Arc::new(AtomicBool::new(false)),
            shutdown_stream: Mutex::new(None),
        })
    }
}

fn writer_main(
    mut stream: PlatformStream,
    rx: Receiver<WriterCmd>,
    max_frame_bytes: usize,
    closed: Arc<AtomicBool>,
) {
    let _ = stream.set_write_timeout(Some(DEFAULT_WRITE_TIMEOUT));
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WriterCmd::Frame(frame) => {
                if write_frame(&mut stream, &frame, max_frame_bytes).is_err() {
                    closed.store(true, Ordering::SeqCst);
                    let _ = stream.shutdown();
                    break;
                }
            }
            WriterCmd::FrameAck(frame, ack) => {
                let ok = write_frame(&mut stream, &frame, max_frame_bytes).is_ok();
                let _ = ack.send(ok);
                if !ok {
                    closed.store(true, Ordering::SeqCst);
                    let _ = stream.shutdown();
                    break;
                }
            }
            WriterCmd::Close => {
                let _ = stream.shutdown();
                closed.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
}

/// Token proving a request id was accepted into the connection's in-flight set.
pub struct RequestToken {
    id: String,
}

impl std::fmt::Debug for RequestToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestToken").field("id", &self.id).finish()
    }
}

/// Cloneable handle used by the Engine to answer a request on its connection.
#[derive(Clone)]
pub struct ConnectionHandle {
    id: u64,
    io: Arc<ConnectionIo>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ConnectionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl ConnectionHandle {
    pub fn new(id: u64, io: Arc<ConnectionIo>) -> Self {
        Self {
            id,
            io,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_closed(&self) -> bool {
        self.io.is_closed()
    }

    /// Registers an in-flight request id. Empty and duplicate in-flight ids are
    /// rejected with `INVALID_REQUEST`.
    pub fn begin_request(&self, id: &str) -> Result<RequestToken, RpcError> {
        if id.is_empty() {
            return Err(RpcError::invalid_request("request id must not be empty"));
        }
        let mut set = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        if !set.insert(id.to_string()) {
            return Err(RpcError::invalid_request(
                "duplicate in-flight request id",
            ));
        }
        Ok(RequestToken { id: id.to_string() })
    }

    pub fn is_in_flight(&self, id: &str) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(id)
    }

    fn finish_request(&self, id: &str) {
        self.in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
    }

    /// Completes a request using the token returned by [`begin_request`].
    pub fn complete(&self, token: RequestToken, response: Response) {
        self.finish_request(&token.id);
        let _ = self.io.send_frame(Frame::Response(response));
    }

    /// Completes a request by id (the id must currently be in flight).
    pub fn respond_by_id(&self, id: &str, response: Response) -> bool {
        self.finish_request(id);
        self.io.send_frame(Frame::Response(response))
    }

    /// Completes a request and waits until the response frame was flushed.
    pub fn respond_by_id_ack(&self, id: &str, response: Response, timeout: Duration) -> bool {
        self.finish_request(id);
        self.io.send_frame_ack(Frame::Response(response), timeout)
    }

    pub fn send_frame(&self, frame: Frame) -> bool {
        self.io.send_frame(frame)
    }

    pub fn send_frame_ack(&self, frame: Frame, timeout: Duration) -> bool {
        self.io.send_frame_ack(frame, timeout)
    }

    pub fn close(&self) {
        self.io.close();
    }
}

/// Server-wide connection registry and limit.
pub struct ServerState {
    engine: EngineHandle,
    token: String,
    max_connections: usize,
    max_frame_bytes: usize,
    handshake_timeout: Duration,
    log: RuntimeLog,
    next_conn_id: AtomicU64,
    active: AtomicUsize,
    connections: Mutex<HashMap<u64, Arc<ConnectionIo>>>,
    closed_cv: Condvar,
}

impl ServerState {
    pub fn new(
        engine: EngineHandle,
        token: String,
        max_connections: usize,
        max_frame_bytes: usize,
        handshake_timeout: Duration,
        log: RuntimeLog,
    ) -> Self {
        Self {
            engine,
            token,
            max_connections,
            max_frame_bytes,
            handshake_timeout,
            log,
            next_conn_id: AtomicU64::new(1),
            active: AtomicUsize::new(0),
            connections: Mutex::new(HashMap::new()),
            closed_cv: Condvar::new(),
        }
    }

    /// Reserves one connection slot; returns false when the limit is reached.
    fn try_reserve(&self) -> bool {
        let mut current = self.active.load(Ordering::SeqCst);
        loop {
            if current >= self.max_connections {
                return false;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    fn release_reserved(&self) {
        let _guard = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        decrement(&self.active);
        self.closed_cv.notify_all();
    }

    fn register(&self, io: Arc<ConnectionIo>) {
        let mut map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(io.id(), io);
    }

    fn unregister(&self, id: u64) {
        let mut map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&id);
        decrement(&self.active);
        self.closed_cv.notify_all();
    }

    pub fn active_connections(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// Closes every live connection immediately (used for hard shutdown paths).
    pub fn close_all_connections(&self) {
        let ios: Vec<Arc<ConnectionIo>> = {
            let map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
            map.values().cloned().collect()
        };
        for io in ios {
            io.close();
        }
    }

    /// Gracefully closes every live connection: queued responses are flushed,
    /// then the stream is shut down so reader threads exit. Connections that do
    /// not finish within `timeout` are hard-closed.
    pub fn close_all_connections_gracefully(&self, timeout: Duration) {
        let ios: Vec<Arc<ConnectionIo>> = {
            let map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
            map.values().cloned().collect()
        };
        let pending: Vec<Arc<ConnectionIo>> = ios
            .into_iter()
            .filter(|io| io.begin_graceful_close())
            .collect();
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        for io in pending {
            io.wait_closed_until(deadline);
        }
    }

    pub fn close_connection(&self, id: u64) {
        let io = {
            let map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
            map.get(&id).cloned()
        };
        if let Some(io) = io {
            io.close();
        }
    }

    /// Waits until all connection reader threads have unregistered and no
    /// connection slot is reserved or live.
    pub fn wait_connections_closed(&self, deadline: std::time::Instant) -> bool {
        let mut map = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if map.is_empty() && self.active.load(Ordering::SeqCst) == 0 {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .closed_cv
                .wait_timeout(map, deadline.saturating_duration_since(now))
                .unwrap_or_else(|p| p.into_inner());
            map = next;
        }
    }
}

fn decrement(counter: &AtomicUsize) {
    let mut current = counter.load(Ordering::SeqCst);
    while current > 0 {
        match counter.compare_exchange_weak(
            current,
            current - 1,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

fn reject_connection(state: &ServerState, stream: PlatformStream) {
    let mut stream = stream;
    let _ = stream.set_write_timeout(Some(ERROR_FRAME_ACK_TIMEOUT));
    let frame = Frame::Error(ErrorFrame {
        code: ErrorCode::Busy,
        message: "too many connections".into(),
        details: json!({ "maxConnections": state.max_connections }),
    });
    let _ = write_frame(&mut stream, &frame, state.max_frame_bytes.max(4096));
    let _ = stream.shutdown();
}

struct ConnectionGuard {
    state: Arc<ServerState>,
    id: u64,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.state.unregister(self.id);
    }
}

/// Accepts one already-reserved connection and serves it on a new thread. The
/// connection is registered before the reader thread starts so drain never sees
/// an empty registry while a starting connection thread still lives.
pub fn spawn_connection(state: &Arc<ServerState>, id: u64, stream: PlatformStream) {
    let writer_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(e) => {
            state
                .log
                .warn("runtime.connection_io_error", json!({ "error": e.to_string() }));
            state.release_reserved();
            return;
        }
    };
    let shutdown_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(e) => {
            state
                .log
                .warn("runtime.connection_io_error", json!({ "error": e.to_string() }));
            state.release_reserved();
            return;
        }
    };
    let io = match ConnectionIo::start(id, writer_stream, shutdown_stream, state.max_frame_bytes) {
        Ok(io) => io,
        Err(e) => {
            state
                .log
                .warn("runtime.connection_io_error", json!({ "error": e.to_string() }));
            state.release_reserved();
            return;
        }
    };
    state.register(io.clone());
    if state.engine.shared().is_draining() {
        io.close();
        state.unregister(id);
        return;
    }
    let thread_state = state.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("swarm-conn-{id}"))
        .spawn(move || {
            let _guard = ConnectionGuard {
                state: thread_state.clone(),
                id,
            };
            handle_connection(stream, id, &thread_state, io);
        });
    if spawned.is_err() {
        state.close_connection(id);
        state.unregister(id);
    }
}

/// Handles a rejected connection when the limit is reached.
pub fn reject_busy(state: &ServerState, stream: PlatformStream) {
    state.log.info("runtime.connection_rejected", json!({ "reason": "maxConnections" }));
    reject_connection(state, stream);
}

pub fn try_admit(state: &ServerState) -> Option<u64> {
    if state.try_reserve() {
        Some(state.next_conn_id.fetch_add(1, Ordering::SeqCst))
    } else {
        None
    }
}

fn handle_connection(
    stream: PlatformStream,
    id: u64,
    state: &Arc<ServerState>,
    io: Arc<ConnectionIo>,
) {
    let conn = ConnectionHandle::new(id, io.clone());
    let mut reader = BufReader::new(stream);

    if let Err(()) = handshake(&mut reader, &conn, state) {
        io.close();
        state.engine.connection_closed(id);
        return;
    }

    if reader.get_ref().set_read_timeout(None).is_err() {
        io.close();
        state.engine.connection_closed(id);
        return;
    }

    request_loop(&mut reader, &conn, state);
    io.close();
    state.engine.connection_closed(id);
}

fn send_error_and_mark(conn: &ConnectionHandle, error: RpcError) {
    let frame = Frame::Error(ErrorFrame::from(error));
    let _ = conn.send_frame_ack(frame, ERROR_FRAME_ACK_TIMEOUT);
}

fn handshake(
    reader: &mut BufReader<PlatformStream>,
    conn: &ConnectionHandle,
    state: &Arc<ServerState>,
) -> Result<(), ()> {
    if reader
        .get_ref()
        .set_read_timeout(Some(state.handshake_timeout))
        .is_err()
    {
        return Err(());
    }
    let frame = match read_frame(reader, state.max_frame_bytes) {
        Ok(Some(frame)) => frame,
        Ok(None) => return Err(()),
        Err(ReadError::Oversize) => {
            send_error_and_mark(
                conn,
                RpcError::new(ErrorCode::FrameTooLarge, "frame exceeds maximum size"),
            );
            return Err(());
        }
        Err(ReadError::InvalidFrame(e)) => {
            if e.message == "unknown frame type" {
                // Spec §4.1: before hello, any frame other than hello (even a
                // frame type this protocol does not know) is UNAUTHENTICATED.
                send_error_and_mark(
                    conn,
                    RpcError::new(ErrorCode::Unauthenticated, "handshake required"),
                );
            } else {
                send_error_and_mark(conn, e);
            }
            return Err(());
        }
        Err(ReadError::Io(e)) => {
            if !crate::ipc::is_timeout_error(&e) {
                // peer disappeared mid-handshake
            }
            return Err(());
        }
    };

    let hello = match frame {
        Frame::Hello(hello) => hello,
        other => {
            let error = match crate::protocol::require_hello(&other) {
                Err(e) => e,
                Ok(_) => unreachable!(),
            };
            send_error_and_mark(conn, error);
            return Err(());
        }
    };

    if let Err(error) = negotiate_version(hello.protocol_version) {
        send_error_and_mark(conn, error);
        return Err(());
    }
    if !constant_time_eq(state.token.as_bytes(), hello.token.as_bytes()) {
        state.log.warn(
            "runtime.auth_failed",
            json!({ "client": hello.client.name, "clientPid": hello.client.pid }),
        );
        send_error_and_mark(
            conn,
            RpcError::new(ErrorCode::Unauthenticated, "authentication failed"),
        );
        return Err(());
    }

    let info = match state.engine.handshake_info() {
        Ok(info) => info,
        Err(error) => {
            send_error_and_mark(conn, error);
            return Err(());
        }
    };
    let ack = build_hello_ack(info);
    if !conn.send_frame_ack(Frame::HelloAck(ack), HELLO_ACK_TIMEOUT) {
        return Err(());
    }
    // Record the authenticated connection.
    state.log.info(
        "runtime.connection_opened",
        json!({
            "connectionId": conn.id(),
            "client": hello.client.name,
            "clientVersion": hello.client.version,
            "protocolVersion": hello.protocol_version,
        }),
    );
    Ok(())
}

fn request_loop(
    reader: &mut BufReader<PlatformStream>,
    conn: &ConnectionHandle,
    state: &Arc<ServerState>,
) {
    loop {
        if conn.is_closed() {
            break;
        }
        match read_frame(reader, state.max_frame_bytes) {
            Ok(None) => break,
            Err(ReadError::Oversize) => {
                send_error_and_mark(
                    conn,
                    RpcError::new(ErrorCode::FrameTooLarge, "frame exceeds maximum size"),
                );
                break;
            }
            Err(ReadError::InvalidFrame(e)) => {
                send_error_and_mark(conn, e);
                break;
            }
            Err(ReadError::Io(_)) => break,
            Ok(Some(frame)) => match frame {
                Frame::Ping => {
                    let _ = conn.send_frame(Frame::Pong);
                }
                Frame::Pong => {}
                Frame::Request(request) => {
                    let id = request.id.clone();
                    match conn.begin_request(&request.id) {
                        Err(error) => {
                            let _ = conn.send_frame(Frame::Response(Response::err(
                                request.id, error,
                            )));
                        }
                        Ok(token) => {
                            drop(token);
                            let shared = state.engine.shared();
                            if !shared.try_start_request() {
                                // Drain already finished; no new request may start.
                                let _ = conn.respond_by_id(
                                    &id,
                                    Response::err(
                                        id.clone(),
                                        RpcError::new(
                                            ErrorCode::ShuttingDown,
                                            "runtime is shutting down",
                                        ),
                                    ),
                                );
                            } else {
                                let send = state.engine.send(EngineMsg::Request {
                                    conn: conn.clone(),
                                    id: id.clone(),
                                    method: request.method,
                                    params: request.params,
                                });
                                if send.is_err() {
                                    shared.request_finished();
                                    let _ = conn.respond_by_id(
                                        &id,
                                        Response::err(
                                            id.clone(),
                                            RpcError::new(
                                                ErrorCode::Internal,
                                                "runtime unavailable",
                                            ),
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                Frame::Cancel(cancel) => {
                    if conn.is_in_flight(&cancel.id) {
                        state.engine.cancel(conn.id(), cancel.id);
                    }
                }
                Frame::Response(_)
                | Frame::Event(_)
                | Frame::StreamClosed(_)
                | Frame::Error(_)
                | Frame::Hello(_)
                | Frame::HelloAck(_) => {
                    send_error_and_mark(
                        conn,
                        RpcError::invalid_request("unexpected frame from client"),
                    );
                    break;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_handle() -> ConnectionHandle {
        ConnectionHandle::new(1, ConnectionIo::test_io())
    }

    #[test]
    fn duplicate_in_flight_request_ids_are_invalid_request() {
        let conn = test_handle();
        let token = conn.begin_request("x").expect("first id accepted");
        let duplicate = conn.begin_request("x").expect_err("duplicate rejected");
        assert_eq!(duplicate.code, ErrorCode::InvalidRequest);
        conn.complete(token, Response::ok("x", json!({})));
        assert!(conn.begin_request("x").is_ok(), "id may be reused after completion");
        let empty = conn.begin_request("").expect_err("empty id rejected");
        assert_eq!(empty.code, ErrorCode::InvalidRequest);
        assert_eq!(conn.id(), 1);
    }
}
