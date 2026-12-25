mod common;
use common::TestRoot;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tango_swarm::ipc::{connect, PlatformListener, PlatformStream};
use tango_swarm::paths::{Endpoint, SwarmRoot};
use tango_swarm::protocol::{decode_line, read_frame, write_frame, Frame, ReadError};

fn accept_within(listener: &PlatformListener, timeout: Duration) -> PlatformStream {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(stream) = listener.accept().unwrap() {
            return stream;
        }
        assert!(
            Instant::now() < deadline,
            "listener did not accept a connection within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn connected_pair(root: &SwarmRoot) -> (PlatformStream, PlatformStream) {
    let ep = root.endpoint();
    let listener = PlatformListener::bind(&ep).unwrap();
    let client_ep = ep.clone();
    let client_thread = std::thread::spawn(move || {
        connect(&client_ep, Duration::from_secs(2)).expect("client connect")
    });
    let server = accept_within(&listener, Duration::from_secs(2));
    let client = client_thread.join().unwrap();
    (client, server)
}

#[test]
fn transport_round_trips_jsonl_frames_and_reports_eof() {
    let t = TestRoot::new("ipc");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let listener = PlatformListener::bind(&ep).unwrap();
    assert_eq!(listener.endpoint(), ep.as_str());
    let client_thread = std::thread::spawn({
        let ep = ep.clone();
        move || {
            let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
            write_frame(&mut s, &Frame::Ping, 4096).unwrap();
            s.flush().unwrap();
            let mut line = String::new();
            BufReader::new(&mut s).read_line(&mut line).unwrap();
            let f = decode_line(line.trim_end().as_bytes()).unwrap();
            assert!(matches!(f, Frame::Pong));
        }
    });
    let mut server = accept_within(&listener, Duration::from_secs(2));
    let got = read_frame(&mut BufReader::new(&mut server), 4096)
        .unwrap()
        .unwrap();
    assert!(matches!(got, Frame::Ping));
    write_frame(&mut server, &Frame::Pong, 4096).unwrap();
    server.flush().unwrap();
    client_thread.join().unwrap();
    // The client has closed its stream; the server observes a clean EOF.
    assert!(read_frame(&mut BufReader::new(&mut server), 4096)
        .unwrap()
        .is_none());
    drop(server);
}

#[test]
fn second_bind_fails_where_first_listener_is_live() {
    let t = TestRoot::new("ipc-bind");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let first = PlatformListener::bind(&ep).unwrap();
    assert!(PlatformListener::bind(&ep).is_err());
    if let Endpoint::Unix(p) = &ep {
        assert!(p.exists(), "socket exists while listener is live");
        drop(first);
        assert!(!p.exists(), "listener drop removes its own socket");
    }
}

#[cfg(unix)]
#[test]
fn dropping_old_listener_does_not_remove_a_new_socket() {
    let t = TestRoot::new("ipc-replace");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let first = PlatformListener::bind(&ep).unwrap();
    let path = match &ep {
        Endpoint::Unix(p) => p.clone(),
        _ => panic!("expected unix endpoint"),
    };
    std::fs::remove_file(&path).unwrap();
    let second = PlatformListener::bind(&ep).unwrap();
    assert!(path.exists());
    drop(first);
    assert!(
        path.exists(),
        "old listener must not unlink the replacement socket"
    );
    drop(second);
    assert!(!path.exists(), "owner listener removes its socket on drop");
}

#[cfg(unix)]
#[test]
fn unix_bind_fails_when_stale_or_foreign_path_exists() {
    let t = TestRoot::new("ipc-stale");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    if let Endpoint::Unix(p) = &ep {
        std::fs::write(p, b"foreign").unwrap();
        assert!(PlatformListener::bind(&ep).is_err());
        assert_eq!(std::fs::read(p).unwrap(), b"foreign");
    }
}

#[test]
fn connect_retries_until_endpoint_starts_listening() {
    let t = TestRoot::new("ipc-retry");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let server_ep = ep.clone();
    let server_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        let listener = PlatformListener::bind(&server_ep).unwrap();
        let mut server = accept_within(&listener, Duration::from_secs(2));
        let frame = read_frame(&mut BufReader::new(&mut server), 4096).unwrap();
        assert!(matches!(frame, Some(Frame::Ping)));
        write_frame(&mut server, &Frame::Pong, 4096).unwrap();
        server.flush().unwrap();
    });
    let started = Instant::now();
    let mut client = connect(&ep, Duration::from_secs(3)).unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "connect returned before listener existed"
    );
    write_frame(&mut client, &Frame::Ping, 4096).unwrap();
    client.flush().unwrap();
    let mut line = String::new();
    BufReader::new(&mut client).read_line(&mut line).unwrap();
    assert!(matches!(
        decode_line(line.trim_end().as_bytes()).unwrap(),
        Frame::Pong
    ));
    server_thread.join().unwrap();
}

#[test]
fn connect_times_out_when_endpoint_never_starts() {
    let t = TestRoot::new("ipc-timeout-connect");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let started = Instant::now();
    let err = connect(&ep, Duration::from_millis(120)).unwrap_err();
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "connect gave up before timeout"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "connect timeout was not bounded"
    );
    assert!(
        matches!(err, tango_swarm::ipc::TransportError::Io(_)),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn unix_endpoint_is_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let t = TestRoot::new("ipc-perm");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let ep = root.endpoint();
    let _l = PlatformListener::bind(&ep).unwrap();
    if let Endpoint::Unix(p) = &ep {
        assert_eq!(
            std::fs::metadata(p).unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        std::fs::metadata(root.path()).unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(
        std::fs::metadata(root.path()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for dir in [
        root.db_dir(),
        root.run_dir(),
        root.objects_dir(),
        root.backups_dir(),
        root.restore_dir(),
    ] {
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o077,
            0,
            "directory {} must be owner-only",
            dir.display()
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_acl_is_current_user_only() {
    let t = TestRoot::new("acl");
    let file = t.path.join("secret.txt");
    std::fs::write(&file, b"x").unwrap();
    tango_swarm::win_acl::apply_current_user_only(&file).unwrap();
    assert!(tango_swarm::win_acl::is_current_user_only(&file).unwrap());
}

#[cfg(windows)]
#[test]
fn windows_root_dirs_and_listener_are_current_user_only() {
    let t = TestRoot::new("win-acl-root");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    assert!(tango_swarm::win_acl::is_current_user_only(root.path()).unwrap());
    assert!(tango_swarm::win_acl::is_current_user_only(&root.run_dir()).unwrap());
    let ep = root.endpoint();
    let _listener = PlatformListener::bind(&ep).unwrap();
    assert_eq!(_listener.endpoint(), ep.as_str());
}

#[test]
fn read_timeout_returns_timeout_and_can_be_cleared() {
    let t = TestRoot::new("ipc-read-timeout");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let (mut client, mut server) = connected_pair(&root);
    server
        .set_read_timeout(Some(Duration::from_millis(60)))
        .unwrap();
    let started = Instant::now();
    {
        let mut reader = BufReader::new(&mut server);
        let err = read_frame(&mut reader, 4096).unwrap_err();
        match err {
            ReadError::Io(e) => assert!(
                matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
                "expected WouldBlock/TimedOut, got {:?}",
                e.kind()
            ),
            other => panic!("expected I/O timeout error, got {other:?}"),
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "read timeout was not bounded"
    );
    server.set_read_timeout(None).unwrap();
    let writer = std::thread::spawn(move || {
        write_frame(&mut client, &Frame::Ping, 4096).unwrap();
        client.flush().unwrap();
        client
    });
    let got = read_frame(&mut BufReader::new(&mut server), 4096)
        .unwrap()
        .unwrap();
    assert!(matches!(got, Frame::Ping));
    let _client = writer.join().unwrap();
}

#[test]
fn write_timeout_can_be_configured() {
    let t = TestRoot::new("ipc-write-timeout");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let (mut client, mut server) = connected_pair(&root);
    server
        .set_write_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    server.set_write_timeout(None).unwrap();
    let reader = std::thread::spawn(move || {
        let got = read_frame(&mut BufReader::new(&mut client), 4096)
            .unwrap()
            .unwrap();
        assert!(matches!(got, Frame::Pong));
    });
    write_frame(&mut server, &Frame::Pong, 4096).unwrap();
    server.flush().unwrap();
    reader.join().unwrap();
}

#[test]
fn try_clone_and_shutdown_unblock_a_blocked_frame_read() {
    let t = TestRoot::new("ipc-shutdown");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let (client, mut server) = connected_pair(&root);
    let mut blocked = server.try_clone().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(&mut blocked);
        let result = read_frame(&mut reader, 4096);
        let unblocked = matches!(result, Ok(None) | Err(ReadError::Io(_)));
        tx.send(unblocked).unwrap();
    });
    std::thread::sleep(Duration::from_millis(80));
    server.shutdown().unwrap();
    let unblocked = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("shutdown did not unblock the cloned stream read");
    assert!(unblocked, "blocked read must end with EOF or I/O error");
    reader_thread.join().unwrap();
    drop(client);
}

#[test]
fn accept_returns_none_without_blocking_forever() {
    let t = TestRoot::new("ipc-accept-none");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let listener = PlatformListener::bind(&root.endpoint()).unwrap();
    let started = Instant::now();
    let got = listener.accept().unwrap();
    assert!(got.is_none(), "no client should be pending");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "accept poll took too long: {:?}",
        started.elapsed()
    );
}
