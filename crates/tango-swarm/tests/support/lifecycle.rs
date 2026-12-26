mod common;
use common::{wait_until, TestRoot};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tango_swarm::lifecycle::{RootLock, RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::{client, config::SwarmConfig};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tango-swarm-runtime")
}

/// Acquires the runtime lock, tolerating the brief window in which another
/// test's concurrent fork+exec child still holds an inherited copy of the lock
/// fd (O_CLOEXEC closes it at exec). A real lock leak still fails the bound.
fn acquire_retrying(root: &SwarmRoot, timeout: Duration) -> Option<RootLock> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(lock) = RootLock::acquire(root) {
            return Some(lock);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Opens a raw connection, completes the hello handshake, and returns a buffered
/// reader positioned after the hello_ack frame.
fn hello_reader(root: &SwarmRoot) -> std::io::BufReader<tango_swarm::ipc::PlatformStream> {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let mut stream = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write_frame(
        &mut stream,
        &Frame::Hello(Hello {
            protocol_version: 1,
            token: token.trim().to_string(),
            client: ClientInfo {
                name: "t".into(),
                version: "0".into(),
                pid: 1,
            },
        }),
        4096,
    )
    .unwrap();
    stream.flush().unwrap();
    let mut reader = std::io::BufReader::new(stream);
    match read_frame(&mut reader, 4096).unwrap().unwrap() {
        Frame::HelloAck(_) => {}
        other => panic!("expected hello_ack, got {other:?}"),
    }
    reader
}

#[test]
fn root_lock_is_exclusive_and_released_on_drop() {
    let t = TestRoot::new("lock");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let first = RootLock::acquire(&root).unwrap();
    assert!(RootLock::acquire(&root).is_err());
    drop(first);
    let _second = acquire_retrying(&root, Duration::from_millis(500))
        .expect("lock must be released on drop");
}

#[test]
fn root_lock_is_exclusive_across_threads() {
    let t = TestRoot::new("lock-thread");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let first = RootLock::acquire(&root).unwrap();
    let root2 = root.clone();
    let held = std::thread::spawn(move || RootLock::acquire(&root2).is_err())
        .join()
        .unwrap();
    assert!(held, "another thread must not acquire the held runtime lock");
    drop(first);
    let _second = acquire_retrying(&root, Duration::from_millis(500))
        .expect("lock must be released on drop");

    // acquire_start uses an independent lock file.
    let start = RootLock::acquire_start(&root).unwrap();
    assert!(RootLock::acquire_start(&root).is_err());
    drop(start);
}

#[test]
fn in_process_server_writes_meta_serves_status_and_shuts_down_cleanly() {
    let t = TestRoot::new("server");
    let root = SwarmRoot::at(&t.path);
    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap()).unwrap();
    assert_eq!(meta["pid"], std::process::id());
    assert_eq!(meta["protocolVersion"], 1);
    assert_eq!(
        meta["schemaVersion"],
        tango_swarm::store::migrations::SCHEMA_VERSION_LATEST
    );
    assert_eq!(meta["authTokenFile"], "auth.token");
    assert_eq!(meta["endpoint"], root.endpoint().as_str());
    assert!(String::from_utf8_lossy(&std::fs::read(root.auth_token()).unwrap()).len() >= 64);

    let client = client::Client::connect_local(&root).unwrap();
    let status = client.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["state"], "running");
    assert_eq!(status["protocolVersion"], 1);
    assert_eq!(
        status["schemaVersion"],
        tango_swarm::store::migrations::SCHEMA_VERSION_LATEST
    );
    assert_eq!(status["runtimeId"], meta["runtimeId"]);
    assert_eq!(status["pid"], std::process::id());
    assert_eq!(status["lastEventSeq"], 0);
    assert_eq!(status["activeSubscriptions"], 0);
    assert_eq!(status["activeProcesses"], 0);
    assert!(status["lastBackup"].is_null());
    assert_eq!(status["disk"]["objects"], 0);
    assert_eq!(status["disk"]["bytes"], 0);
    assert!(status["uptimeMs"].as_u64().is_some());
    assert_eq!(status["startedAtMs"], meta["startedAtMs"]);
    let shutdown = client
        .request("runtime.shutdown", serde_json::json!({"graceMs": 500}))
        .unwrap();
    assert_eq!(shutdown["accepted"], true);
    drop(client);
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(!root.runtime_meta().exists());
    assert!(
        acquire_retrying(&root, Duration::from_millis(500)).is_some(),
        "lock must be free after shutdown"
    );
    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let log_path = root.path().join("logs").join("runtime.log");
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(!log.contains(token.trim()), "token must never be logged");
    assert!(log.contains("runtime.start"));
    assert!(log.contains("runtime.stopped"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "runtime.log must be private");
    }
}

#[test]
fn second_server_on_same_root_is_rejected_while_first_runs() {
    let t = TestRoot::new("second");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let err = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .err()
        .expect("second server must fail");
    assert!(matches!(err, tango_swarm::lifecycle::ServerError::AlreadyRunning));
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn wrong_token_and_pre_handshake_request_are_rejected() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("auth");
    let root = SwarmRoot::at(&t.path);
    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let ep = root.endpoint();

    // request without hello
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(
        &mut s,
        &Frame::Request(Request {
            id: "1".into(),
            method: "runtime.status".into(),
            params: serde_json::json!({}),
        }),
        4096,
    )
    .unwrap();
    use std::io::{BufRead, Write};
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    let f = decode_line(line.trim_end().as_bytes()).unwrap();
    match f {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected error, got {other:?}"),
    }
    drop(s);

    // wrong token
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(
        &mut s,
        &Frame::Hello(Hello {
            protocol_version: 1,
            token: "wrong".into(),
            client: ClientInfo {
                name: "t".into(),
                version: "0".into(),
                pid: 1,
            },
        }),
        4096,
    )
    .unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected error, got {other:?}"),
    }
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn pre_handshake_ping_and_unknown_frame_types_are_unauthenticated() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("pre-handshake-ping");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let ep = root.endpoint();

    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write_frame(&mut s, &Frame::Ping, 4096).unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected UNAUTHENTICATED for pre-handshake ping, got {other:?}"),
    }
    drop(s);

    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s.write_all(b"{\"type\":\"mystery\"}\n").unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Unauthenticated),
        other => panic!("expected UNAUTHENTICATED for unknown pre-handshake frame, got {other:?}"),
    }
    drop(s);

    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn wrong_protocol_version_and_bad_handshake_frames_are_rejected() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("version");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let ep = root.endpoint();

    // Unsupported protocol version, even with a valid token.
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(
        &mut s,
        &Frame::Hello(Hello {
            protocol_version: 99,
            token: token.trim().to_string(),
            client: ClientInfo {
                name: "t".into(),
                version: "0".into(),
                pid: 1,
            },
        }),
        4096,
    )
    .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => {
            assert_eq!(e.code, ErrorCode::UnsupportedProtocol);
            assert_eq!(e.details["supported"], serde_json::json!([1]));
        }
        other => panic!("expected error, got {other:?}"),
    }
    drop(s);

    // Malformed JSON first frame.
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    s.write_all(b"not json\n").unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::InvalidRequest),
        other => panic!("expected error, got {other:?}"),
    }
    drop(s);

    // Unsupported frame type after a successful handshake.
    let c = client::Client::connect_local(&root).unwrap();
    let mut s = connect(&ep, Duration::from_secs(2)).unwrap();
    write_frame(
        &mut s,
        &Frame::Hello(Hello {
            protocol_version: 1,
            token: token.trim().to_string(),
            client: ClientInfo {
                name: "t".into(),
                version: "0".into(),
                pid: 1,
            },
        }),
        4096,
    )
    .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    assert!(matches!(
        decode_line(line.trim_end().as_bytes()).unwrap(),
        Frame::HelloAck(_)
    ));
    s.write_all(b"{\"type\":\"bogus\"}\n").unwrap();
    s.flush().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut s).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::InvalidRequest),
        other => panic!("expected error, got {other:?}"),
    }
    drop(s);

    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn post_handshake_oversized_frame_returns_frame_too_large() {
    use tango_swarm::protocol::*;
    let t = TestRoot::new("oversize-post");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.max_frame_bytes = 4096;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let mut reader = hello_reader(&root);
    let big = format!(
        "{{\"type\":\"request\",\"id\":\"big\",\"method\":\"runtime.status\",\"params\":{{\"pad\":\"{}\"}}}}\n",
        "x".repeat(5000)
    );
    reader.get_mut().write_all(big.as_bytes()).unwrap();
    reader.get_mut().flush().unwrap();
    match read_frame(&mut reader, 65536).unwrap().unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::FrameTooLarge),
        other => panic!("expected FRAME_TOO_LARGE, got {other:?}"),
    }
    drop(reader);

    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn handshake_ack_reports_runtime_identity_and_capabilities() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("hello-ack");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let mut s = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    write_frame(
        &mut s,
        &Frame::Hello(Hello {
            protocol_version: 1,
            token: token.trim().to_string(),
            client: ClientInfo {
                name: "t".into(),
                version: "0".into(),
                pid: 1,
            },
        }),
        4096,
    )
    .unwrap();

    // ping/pong before any request
    write_frame(&mut s, &Frame::Ping, 4096).unwrap();
    let mut reader = std::io::BufReader::new(&mut s);
    match read_frame(&mut reader, 4096).unwrap().unwrap() {
        Frame::HelloAck(ack) => {
            assert_eq!(ack.protocol_version, 1);
            assert_eq!(
                ack.schema_version,
                tango_swarm::store::migrations::SCHEMA_VERSION_LATEST
            );
            assert_eq!(ack.pid, std::process::id());
            assert!(ack.capabilities.iter().any(|c| c == "events"));
            let meta: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap())
                    .unwrap();
            assert_eq!(ack.runtime_id, meta["runtimeId"]);
            assert_eq!(ack.runtime_version, meta["runtimeVersion"]);
        }
        other => panic!("expected hello_ack, got {other:?}"),
    }
    match read_frame(&mut reader, 4096).unwrap().unwrap() {
        Frame::Pong => {}
        other => panic!("expected pong, got {other:?}"),
    }
    // Pipelined requests and duplicate in-flight ids.
    let first = r#"{"type":"request","id":"a","method":"runtime.status","params":{}}"#;
    let second = r#"{"type":"request","id":"a","method":"runtime.status","params":{}}"#;
    reader
        .get_mut()
        .write_all(format!("{first}\n{second}\n").as_bytes())
        .unwrap();
    reader.get_mut().flush().unwrap();
    let mut ok_seen = false;
    let mut dup_seen = false;
    for _ in 0..2 {
        match read_frame(&mut reader, 4096).unwrap().unwrap() {
            Frame::Response(r) if r.ok => ok_seen = true,
            Frame::Response(r) => {
                let e = r.error.unwrap();
                assert_eq!(e.code, ErrorCode::InvalidRequest);
                dup_seen = true;
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert!(ok_seen, "the first request must succeed");
    // Duplicate ids are only rejected while the previous id is still in flight;
    // a fast runtime may complete the first request before reading the second.
    // Deterministic duplicate rejection is covered by the server unit test
    // `duplicate_in_flight_request_ids_are_invalid_request`.
    let _ = dup_seen;
    drop(reader);

    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn stale_metadata_after_kill_is_recovered_by_next_start() {
    let t = TestRoot::new("stale");
    let root = SwarmRoot::at(&t.path);
    let mut child = Command::new(bin())
        .args(["serve", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", t.config_home())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_until(
        || root.runtime_meta().exists() && client::Client::connect_local(&root).is_ok(),
        Duration::from_secs(10)
    ));
    // Child::kill is SIGKILL on Unix and TerminateProcess on Windows, so the
    // runtime cannot clean up runtime.json or the socket.
    child.kill().unwrap();
    let _ = child.wait();
    assert!(root.runtime_meta().exists(), "stale meta expected before recovery");

    let opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    let srv = RunningServer::start(opts).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn connect_or_start_spawns_once_and_idle_exit_stops_it() {
    let t = TestRoot::new("ensure");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"swarm":{"idleExitSeconds":1,"shutdownGraceMs":500}}"#,
    )
    .unwrap();
    let root = SwarmRoot::at(&t.path);
    let cfg = SwarmConfig::load_from_home(&home).unwrap();
    let c = client::ensure_runtime_with_binary(
        &root,
        &cfg,
        Some(&home),
        std::path::Path::new(bin()),
    )
    .unwrap();
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );
    drop(c);
    // Only read-only status queries must not keep the runtime alive.
    let started = Instant::now();
    assert!(
        wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(8)),
        "runtime did not idle-exit"
    );
    assert!(started.elapsed() < Duration::from_secs(8));

    let c2 = client::ensure_runtime_with_binary(
        &root,
        &cfg,
        Some(&home),
        std::path::Path::new(bin()),
    )
    .unwrap();
    assert_eq!(
        c2.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );
    c2.request("runtime.shutdown", serde_json::json!({})).unwrap();
    assert!(wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(5)));
}

#[test]
fn concurrent_ensure_runtime_spawns_one_runtime_for_both_callers() {
    let t = TestRoot::new("ensure-concurrent");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"swarm":{"shutdownGraceMs":500}}"#,
    )
    .unwrap();
    let root = SwarmRoot::at(&t.path);
    let binary = std::path::PathBuf::from(bin());

    let spawn = |root: SwarmRoot, home: std::path::PathBuf, binary: std::path::PathBuf| {
        std::thread::spawn(move || {
            let cfg = SwarmConfig::load_from_home(&home).unwrap();
            client::ensure_runtime_with_binary(&root, &cfg, Some(&home), &binary)
        })
    };
    let h1 = spawn(root.clone(), home.clone(), binary.clone());
    let h2 = spawn(root.clone(), home.clone(), binary.clone());
    let c1 = h1.join().unwrap().expect("first ensure_runtime");
    let c2 = h2.join().unwrap().expect("second ensure_runtime");
    assert_eq!(
        c1.hello_ack().runtime_id,
        c2.hello_ack().runtime_id,
        "both callers must connect to the same runtime"
    );
    assert_eq!(c1.hello_ack().pid, c2.hello_ack().pid);
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap()).unwrap();
    assert_eq!(meta["pid"], serde_json::json!(c1.hello_ack().pid));
    assert_eq!(
        c1.request("runtime.status", serde_json::json!({})).unwrap()["runtimeId"],
        meta["runtimeId"]
    );
    assert_eq!(
        c2.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );
    c1.request("runtime.shutdown", serde_json::json!({})).unwrap();
    assert!(wait_until(
        || !root.runtime_meta().exists(),
        Duration::from_secs(5)
    ));
    assert!(
        acquire_retrying(&root, Duration::from_millis(1000)).is_some(),
        "lock must be released after shutdown"
    );
    drop(c1);
    drop(c2);
}

#[test]
fn emit_event_increments_status_last_event_seq() {
    let t = TestRoot::new("emit");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["lastEventSeq"],
        0
    );
    assert_eq!(
        srv.emit_event("test.event", serde_json::json!({"n": 1}))
            .unwrap(),
        1
    );
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["lastEventSeq"],
        1
    );
    assert_eq!(
        srv.emit_event("test.event", serde_json::json!({"n": 2}))
            .unwrap(),
        2
    );
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["lastEventSeq"],
        2
    );
    drop(c);
    let c2 = client::Client::connect_local(&root).unwrap();
    assert_eq!(c2.hello_ack().last_event_seq, 2);
    c2.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn runtime_id_is_stable_across_restarts() {
    let t = TestRoot::new("runtime-id");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let first: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap()).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["runtimeId"],
        first["runtimeId"]
    );
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let second: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.runtime_meta()).unwrap()).unwrap();
    assert_eq!(first["runtimeId"], second["runtimeId"]);
    let c = client::Client::connect_local(&root).unwrap();
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["runtimeId"],
        first["runtimeId"]
    );
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn startup_failure_on_corrupt_database_cleans_up_and_returns_store_error() {
    let t = TestRoot::new("corrupt-db");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    std::fs::write(root.db_path(), b"this is not a sqlite database").unwrap();
    let started = Instant::now();
    let err = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .err()
        .expect("startup must fail on a corrupt database");
    assert!(
        matches!(err, tango_swarm::lifecycle::ServerError::Store(_)),
        "expected the real store error, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "startup error must not wait for the 10s ready timeout"
    );
    assert!(!root.runtime_meta().exists());
    #[cfg(unix)]
    if let tango_swarm::paths::Endpoint::Unix(path) = root.endpoint() {
        assert!(!path.exists(), "startup failure must not leave a socket");
    }
    assert!(
        acquire_retrying(&root, Duration::from_millis(500)).is_some(),
        "startup failure must release the lock"
    );
    assert!(!root.path().join("logs").join("runtime.log").exists());
}

#[test]
fn startup_failure_on_ensure_dirs_returns_io_error_immediately() {
    let t = TestRoot::new("bad-root");
    let blocked = t.path.join("root-is-a-file");
    std::fs::write(&blocked, b"x").unwrap();
    let root = SwarmRoot::at(&blocked);
    let started = Instant::now();
    let err = RunningServer::start(ServerOptions::new(root, SwarmConfig::default()))
        .err()
        .expect("startup must fail when the root path is a file");
    assert!(
        matches!(err, tango_swarm::lifecycle::ServerError::Io(_)),
        "expected the underlying I/O error, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "ensure_dirs error must not wait for the 10s ready timeout"
    );
}

#[cfg(unix)]
#[test]
fn startup_failure_on_bind_cleans_up_and_returns_bind_error() {
    let t = TestRoot::new("bind-fail");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let endpoint_path = match root.endpoint() {
        tango_swarm::paths::Endpoint::Unix(path) => path,
        other => panic!("expected a unix endpoint, got {other:?}"),
    };
    std::fs::write(&endpoint_path, b"foreign file").unwrap();
    let started = Instant::now();
    let err = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .err()
        .expect("startup must fail when the endpoint is not a socket");
    assert!(
        matches!(err, tango_swarm::lifecycle::ServerError::Bind(_)),
        "expected the real bind error, got {err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!root.runtime_meta().exists());
    assert!(
        endpoint_path.exists(),
        "a foreign file at the endpoint path must not be removed"
    );
    assert_eq!(std::fs::read(&endpoint_path).unwrap(), b"foreign file");
    assert!(
        acquire_retrying(&root, Duration::from_millis(500)).is_some(),
        "startup failure must release the lock"
    );
}

#[test]
fn runtime_shutdown_clamps_huge_grace_ms() {
    let t = TestRoot::new("huge-grace");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    let err = c
        .request("runtime.shutdown", serde_json::json!({"graceMs": -1}))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    assert_eq!(
        c.request("runtime.status", serde_json::json!({})).unwrap()["state"],
        "running"
    );

    let started = Instant::now();
    let shutdown = c
        .request("runtime.shutdown", serde_json::json!({"graceMs": u64::MAX}))
        .unwrap();
    assert_eq!(shutdown["accepted"], true);
    drop(c);
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "huge graceMs must not hang shutdown"
    );
    assert!(!root.runtime_meta().exists());
}

#[test]
fn drain_completes_queued_read_only_request_and_rejects_mutations() {
    use tango_swarm::protocol::*;
    let t = TestRoot::new("drain-order");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let mut reader = hello_reader(&root);
    let pipelined = concat!(
        "{\"type\":\"request\",\"id\":\"sd\",\"method\":\"runtime.shutdown\",\"params\":{\"graceMs\":1000}}\n",
        "{\"type\":\"request\",\"id\":\"st\",\"method\":\"runtime.status\",\"params\":{}}\n",
        "{\"type\":\"request\",\"id\":\"bk\",\"method\":\"backup.create\",\"params\":{}}\n"
    );
    reader.get_mut().write_all(pipelined.as_bytes()).unwrap();
    reader.get_mut().flush().unwrap();
    let mut responses = std::collections::HashMap::new();
    for _ in 0..3 {
        match read_frame(&mut reader, 4096).unwrap().unwrap() {
            Frame::Response(r) => {
                responses.insert(r.id.clone(), r);
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert!(
        responses["sd"].ok,
        "shutdown must be accepted: {:?}",
        responses["sd"].error
    );
    let status = &responses["st"];
    assert!(
        status.ok,
        "queued read-only status must complete during drain: {:?}",
        status.error
    );
    assert_eq!(status.result.as_ref().unwrap()["state"], "draining");
    let backup = &responses["bk"];
    assert!(!backup.ok);
    assert_eq!(
        backup.error.as_ref().unwrap().code,
        ErrorCode::ShuttingDown
    );
    drop(reader);
    let outcome = srv.wait().unwrap();
    assert_eq!(outcome.exit_code, 0);
}

#[test]
fn idle_tracker_uses_fake_time_and_does_not_reset_on_status() {
    use tango_swarm::lifecycle::IdleTracker;
    let mut tracker = IdleTracker::new(60);
    tracker.set_idle(true, 1000);
    tracker.read_only_query(1500); // must not refresh idle start
    assert!(!tracker.should_exit(60_999));
    assert!(tracker.should_exit(61_000));
    tracker.set_idle(false, 70_000);
    tracker.set_idle(true, 80_000);
    assert!(!tracker.should_exit(100_000), "timer restarts from new idle transition");
    assert!(tracker.should_exit(140_000));

    // disabled idle timer never exits
    let mut disabled = IdleTracker::new(0);
    disabled.set_idle(true, 0);
    assert!(!disabled.should_exit(i64::MAX));
    // never idle -> never exits
    let mut busy = IdleTracker::new(1);
    busy.set_idle(false, 0);
    assert!(!busy.should_exit(10_000));
}

#[test]
fn token_file_is_private_valid_and_reused_across_restarts() {
    let t = TestRoot::new("token");
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let first = std::fs::read_to_string(root.auth_token()).unwrap();
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.auth_token()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let second = std::fs::read_to_string(root.auth_token()).unwrap();
    assert_eq!(first, second, "token must not rotate across restarts");
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn insecure_token_permissions_refuse_start() {
    use std::os::unix::fs::PermissionsExt;
    let t = TestRoot::new("bad-perm");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    std::fs::write(root.auth_token(), "a".repeat(64)).unwrap();
    std::fs::set_permissions(root.auth_token(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default()))
        .err()
        .expect("insecure token permissions must refuse startup");
    assert!(matches!(
        err,
        tango_swarm::lifecycle::ServerError::InsecurePermissions(_)
    ));
    assert!(!root.runtime_meta().exists(), "startup failure must not leave metadata");
    assert!(
        acquire_retrying(&root, Duration::from_millis(500)).is_some(),
        "startup failure must release the lock"
    );

    std::fs::set_permissions(root.auth_token(), std::fs::Permissions::from_mode(0o600)).unwrap();
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn client_request_error_mapping_and_not_running() {
    use tango_swarm::client::ClientError;
    use tango_swarm::protocol::ErrorCode;
    let t = TestRoot::new("client-errors");
    let root = SwarmRoot::at(&t.path);
    let err = client::Client::connect_local(&root).err().unwrap();
    assert!(matches!(err, ClientError::NotRunning), "got {err:?}");

    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = client::Client::connect_local(&root).unwrap();
    let err = c.request("no.such.method", serde_json::json!({})).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    let err = c
        .request("runtime.shutdown", serde_json::json!({"graceMs": "nope"}))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);

    // Connecting with a bad token through the raw constructor is rejected.
    let err = client::Client::connect(&root.endpoint(), "deadbeef").err().unwrap();
    assert!(matches!(
        err,
        ClientError::Rpc(ref e) if e.code == ErrorCode::Unauthenticated
    ));

    let shutdown = c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    assert_eq!(shutdown["accepted"], true);
    srv.wait().unwrap();

    // With the token still on disk but no runtime listening, connect_local must
    // fail fast instead of retrying a full 2s connect timeout.
    let started = Instant::now();
    let err = client::Client::connect_local(&root).err().unwrap();
    assert!(matches!(err, ClientError::NotRunning), "got {err:?}");
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "connect_local must fail fast for a stopped runtime"
    );
}

#[cfg(unix)]
#[test]
fn sigterm_gracefully_stops_child_runtime() {
    let t = TestRoot::new("sigterm");
    let root = SwarmRoot::at(&t.path);
    let mut child = Command::new(bin())
        .args(["serve", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", t.config_home())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_until(
        || client::Client::connect_local(&root).is_ok(),
        Duration::from_secs(10)
    ));
    let pid = child.id() as i32;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("runtime did not exit after SIGTERM");
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    assert_eq!(status.code(), Some(0));
    assert!(!root.runtime_meta().exists(), "metadata must be removed on signal shutdown");
    assert!(
        acquire_retrying(&root, Duration::from_millis(500)).is_some(),
        "lock must be released on signal shutdown"
    );
}

#[test]
fn status_polling_does_not_reset_idle_exit_timer() {
    let t = TestRoot::new("idle-status");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"swarm":{"idleExitSeconds":1,"shutdownGraceMs":300}}"#,
    )
    .unwrap();
    let root = SwarmRoot::at(&t.path);
    let mut child = Command::new(bin())
        .args(["serve", "--root"])
        .arg(root.path())
        .env("TANGO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_until(
        || client::Client::connect_local(&root).is_ok(),
        Duration::from_secs(10)
    ));
    // Keep issuing read-only status requests past the 1 s idle window: they
    // must not refresh the idle timer, so the runtime still exits.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut polls = 0u32;
    while Instant::now() < deadline && root.runtime_meta().exists() {
        if let Ok(c) = client::Client::connect_local(&root) {
            if c.request("runtime.status", serde_json::json!({})).is_ok() {
                polls += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    assert!(polls >= 1, "status polling never reached the runtime");
    assert!(
        wait_until(|| !root.runtime_meta().exists(), Duration::from_secs(5)),
        "read-only status polling must not keep the runtime alive"
    );
    assert!(
        wait_until(|| child.try_wait().ok().flatten().is_some(), Duration::from_secs(5)),
        "runtime process did not exit after idle exit"
    );
    let _ = child.wait();
}

#[test]
fn handshake_timeout_closes_silent_connection() {
    use tango_swarm::ipc::connect;
    let t = TestRoot::new("hs-timeout");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.handshake_timeout_ms = 150;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let started = Instant::now();
    let mut s = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut buf = [0u8; 64];
    match std::io::Read::read(&mut s, &mut buf) {
        Ok(0) => {}
        Err(_) => {}
        Ok(n) => panic!("server must close a silent connection, got {n} bytes"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "silent connection was not closed within the handshake timeout"
    );
    drop(s);
    let c = client::Client::connect_local(&root).unwrap();
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}

#[test]
fn connection_limit_and_oversized_handshake_return_structured_errors() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("limits");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.max_connections = 1;
    cfg.max_frame_bytes = 4096;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let first = client::Client::connect_local(&root).unwrap();
    let mut second = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
    second.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut second).read_line(&mut line).unwrap();
    match decode_line(line.trim_end().as_bytes()).unwrap() {
        Frame::Error(e) => assert_eq!(e.code, ErrorCode::Busy),
        other => panic!("expected BUSY, got {other:?}"),
    }
    drop(second);
    drop(first);

    let token = std::fs::read_to_string(root.auth_token()).unwrap();
    let hello = format!(
        "{{\"type\":\"hello\",\"protocolVersion\":1,\"token\":\"{}\",\"client\":{{\"name\":\"t\",\"version\":\"0\",\"pid\":1}},\"pad\":\"{}\"}}\n",
        token.trim(),
        "x".repeat(5000)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut third = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
        third.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        third.write_all(hello.as_bytes()).unwrap();
        third.flush().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&mut third).read_line(&mut line).unwrap();
        match decode_line(line.trim_end().as_bytes()).unwrap() {
            Frame::Error(e) if e.code == ErrorCode::FrameTooLarge => break,
            Frame::Error(e) if e.code == ErrorCode::Busy && Instant::now() < deadline => {
                // The first connection's slot may not be released yet.
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            other => panic!("expected FRAME_TOO_LARGE, got {other:?}"),
        }
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let c = loop {
        match client::Client::connect_local(&root) {
            Ok(c) => break c,
            Err(_) if Instant::now() >= deadline => {
                panic!("runtime did not accept a new connection after the limit test")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    c.request("runtime.shutdown", serde_json::json!({})).unwrap();
    srv.wait().unwrap();
}
