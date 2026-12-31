use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use tango_swarm::config::{ModelProxyConfig, SwarmConfig};
use tango_swarm::model_proxy::{
    authorize_request, proxy_sse, proxy_sse_with_callback, spawn_proxy_worker, ModelProxy,
    PendingProxy, ProviderTarget, ProxyError, ProxyErrorKind, ProxyJob, RequestData,
};

fn sample_request(body: Value) -> RequestData {
    RequestData {
        member_id: "m-1".into(),
        swarm_id: "s-1".into(),
        task_id: "t-1".into(),
        lease_id: "lease-1".into(),
        fencing_token: 7,
        body,
    }
}

fn read_http_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut raw = Vec::new();
    let mut buffer = [0u8; 1024];
    let mut header_end = None;
    let mut content_length = 0usize;
    loop {
        let read = stream.read(&mut buffer).unwrap_or(0);
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if header_end.is_none() {
            if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                header_end = Some(position + 4);
                let head = String::from_utf8_lossy(&raw[..position]).to_string();
                for line in head.lines() {
                    if let Some((name, value)) = line.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if raw.len() >= end + content_length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn write_chunk(stream: &mut TcpStream, data: &[u8]) {
    let head = format!("{:x}\r\n", data.len());
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(data).unwrap();
    stream.write_all(b"\r\n").unwrap();
    stream.flush().unwrap();
}

#[test]
fn proxy_streams_sse_chunks_and_returns_complete_response_bytes() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let raw = read_http_request(&mut stream);
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let head_lower = head.to_ascii_lowercase();
        assert!(
            head.starts_with("POST /v1/chat/completions HTTP/1.1"),
            "{head}"
        );
        assert!(
            head_lower.contains("authorization: bearer sk-test-token"),
            "{head}"
        );
        assert!(
            head_lower.contains("content-type: application/json"),
            "{head}"
        );
        assert!(head_lower.contains("accept: text/event-stream"), "{head}");
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            parsed,
            json!({
                "model": "test-model",
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}]
            })
        );

        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\n\
                  Content-Type: text/event-stream\r\n\
                  Transfer-Encoding: chunked\r\n\
                  Connection: close\r\n\r\n",
            )
            .unwrap();
        stream.flush().unwrap();
        write_chunk(&mut stream, b"data: {\"delta\":\"hel\"}\n\n");
        // Only finish the response after the consumer observed the first chunk,
        // proving the proxy does not buffer the whole SSE body before forwarding.
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        write_chunk(&mut stream, b"data: {\"delta\":\"lo\"}\n\n");
        stream.write_all(b"0\r\n\r\n").unwrap();
        stream.flush().unwrap();
    });

    let authorize_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&authorize_calls);
    let target = ProviderTarget::new(format!("http://{addr}/v1/chat/completions"))
        .unwrap()
        .with_bearer_token("sk-test-token")
        .unwrap();
    let proxy = ModelProxy::start(target, move |request| {
        calls.fetch_add(1, Ordering::SeqCst);
        if request.member_id == "m-1"
            && request.swarm_id == "s-1"
            && request.task_id == "t-1"
            && request.lease_id == "lease-1"
            && request.fencing_token == 7
        {
            Ok(())
        } else {
            Err(ProxyError::unauthorized("lease/fencing mismatch"))
        }
    })
    .unwrap();

    let request = sample_request(json!({
        "model": "test-model",
        "stream": true,
        "messages": [{"role": "user", "content": "hi"}]
    }));
    let mut pending: PendingProxy = proxy.submit_streaming(request).unwrap();
    let chunks = pending.chunks.take().unwrap();
    let first = chunks.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        String::from_utf8_lossy(&first).contains("hel"),
        "unexpected first chunk: {:?}",
        String::from_utf8_lossy(&first)
    );
    release_tx.send(()).unwrap();

    let mut streamed = first;
    while let Ok(chunk) = chunks.recv_timeout(Duration::from_secs(5)) {
        streamed.extend_from_slice(&chunk);
    }
    drop(chunks);
    let response = pending
        .completion
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let expected = b"data: {\"delta\":\"hel\"}\n\ndata: {\"delta\":\"lo\"}\n\n";
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("text/event-stream"));
    assert_eq!(response.body, expected);
    assert_eq!(streamed, expected);
    assert_eq!(authorize_calls.load(Ordering::SeqCst), 1);

    proxy.shutdown();
    server.join().unwrap();
}

#[test]
fn authorization_and_structure_are_checked_before_upstream_contact() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let target = ProviderTarget::new(format!("http://{addr}/v1/chat")).unwrap();
    let request = sample_request(json!({"stream": true, "model": "m"}));

    let err = proxy_sse(&request, &target, |seen| {
        assert_eq!(seen.lease_id, "lease-1");
        Err(ProxyError::unauthorized("lease expired"))
    })
    .unwrap_err();
    assert_eq!(err.kind, ProxyErrorKind::Unauthorized);
    assert!(
        listener.accept().is_err(),
        "provider must not be contacted when authorization denies the request"
    );

    let called = Arc::new(AtomicBool::new(false));
    let was_called = Arc::clone(&called);
    let malformed = RequestData {
        member_id: String::new(),
        ..request.clone()
    };
    let err = proxy_sse(&malformed, &target, move |_| {
        was_called.store(true, Ordering::SeqCst);
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err.kind, ProxyErrorKind::InvalidRequest);
    assert!(!called.load(Ordering::SeqCst));
    assert!(listener.accept().is_err());

    let chunk_called = Arc::new(AtomicBool::new(false));
    let callback_flag = Arc::clone(&chunk_called);
    let err = proxy_sse_with_callback(
        &request,
        &target,
        |_| Err(ProxyError::unauthorized("denied")),
        |_| {
            callback_flag.store(true, Ordering::SeqCst);
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ProxyErrorKind::Unauthorized);
    assert!(!chunk_called.load(Ordering::SeqCst));
    assert!(listener.accept().is_err());

    let ok = authorize_request(&request, |_| Ok(()));
    assert!(ok.is_ok());
}

#[test]
fn worker_thread_handles_concurrent_requests_statuses_and_limits() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let raw = read_http_request(&mut stream);
            let (_, body) = raw.split_once("\r\n\r\n").unwrap();
            let parsed: Value = serde_json::from_str(body).unwrap();
            match parsed["mode"].as_str().unwrap() {
                "error" => {
                    let payload = br#"{"error":"rate_limited"}"#;
                    let response = format!(
                        "HTTP/1.1 429 Too Many Requests\r\n\
                         Content-Type: application/json\r\n\
                         Retry-After: 3\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        payload.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.write_all(payload).unwrap();
                }
                "huge" => {
                    let payload = vec![b'x'; 512];
                    let response = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: text/event-stream\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        payload.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.write_all(&payload).unwrap();
                }
                "ok" => {
                    let payload = b"data: ok\n\n";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: text/event-stream\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        payload.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.write_all(payload).unwrap();
                }
                other => panic!("unexpected mode {other}"),
            }
            stream.flush().unwrap();
        }
    });

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let target = ProviderTarget::new(format!("http://{addr}/v1/chat/completions"))
        .unwrap()
        .with_bearer_token("sk-worker-token")
        .unwrap()
        .with_max_response_bytes(64)
        .with_timeouts(
            Duration::from_secs(3),
            Duration::from_secs(5),
            Duration::from_secs(3),
        );
    let proxy = ModelProxy::start(target, move |request| {
        counter.fetch_add(1, Ordering::SeqCst);
        if request.lease_id == "revoked" {
            Err(ProxyError::unauthorized("revoked lease"))
        } else {
            Ok(())
        }
    })
    .unwrap();

    let pending_error = proxy
        .submit(sample_request(json!({
            "stream": true,
            "mode": "error"
        })))
        .unwrap();
    let pending_huge = proxy
        .submit(sample_request(json!({
            "stream": true,
            "mode": "huge"
        })))
        .unwrap();
    let pending_ok = proxy
        .submit(sample_request(json!({
            "stream": true,
            "mode": "ok"
        })))
        .unwrap();

    let response_error = pending_error.wait().unwrap();
    assert_eq!(response_error.status, 429);
    assert_eq!(
        response_error.content_type.as_deref(),
        Some("application/json")
    );
    assert_eq!(response_error.retry_after_ms, Some(3000));
    assert_eq!(response_error.body, br#"{"error":"rate_limited"}"#);

    let huge_err = pending_huge.wait().unwrap_err();
    assert_eq!(huge_err.kind, ProxyErrorKind::ResponseTooLarge);

    let response_ok = pending_ok.wait().unwrap();
    assert_eq!(response_ok.status, 200);
    assert_eq!(response_ok.body, b"data: ok\n\n");

    let revoked = RequestData {
        lease_id: "revoked".into(),
        ..sample_request(json!({"stream": true, "mode": "ok"}))
    };
    let revoked_err = proxy.request(revoked).unwrap_err();
    assert_eq!(revoked_err.kind, ProxyErrorKind::Unauthorized);

    assert_eq!(calls.load(Ordering::SeqCst), 4);
    proxy.shutdown();
    server.join().unwrap();
}

#[test]
fn proxy_worker_accepts_request_data_jobs_over_mpsc() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let raw = read_http_request(&mut stream);
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /v1/messages HTTP/1.1"), "{head}");
        let parsed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["stream"], json!(true));
        let payload = b"data: {\"type\":\"message_stop\"}\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/event-stream\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            payload.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        stream.write_all(payload).unwrap();
        stream.flush().unwrap();
    });

    let target = ProviderTarget::new(format!("http://{addr}/v1/messages"))
        .unwrap()
        .with_header("x-api-key", "sk-internal")
        .unwrap();
    let (job_tx, job_rx) = mpsc::channel::<ProxyJob>();
    let worker = spawn_proxy_worker(target, job_rx, |request| {
        if request.member_id == "m-1" && request.task_id == "t-1" {
            Ok(())
        } else {
            Err(ProxyError::unauthorized("unknown member"))
        }
    })
    .unwrap();

    let (job, pending) = ProxyJob::new(sample_request(json!({
        "model": "claude",
        "stream": true,
        "messages": []
    })));
    job_tx.send(job).unwrap();
    let response = pending.wait().unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"data: {\"type\":\"message_stop\"}\n\n");

    let (denied_job, denied_pending) = ProxyJob::new(RequestData {
        member_id: "other".into(),
        ..sample_request(json!({"stream": true}))
    });
    job_tx.send(denied_job).unwrap();
    let denied = denied_pending.wait().unwrap_err();
    assert_eq!(denied.kind, ProxyErrorKind::Unauthorized);

    drop(job_tx);
    worker.wait();
    server.join().unwrap();
}

#[test]
fn proxy_reports_upstream_connection_failures() {
    let port = {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let target = ProviderTarget::new(format!("http://127.0.0.1:{port}/v1/chat"))
        .unwrap()
        .with_timeouts(
            Duration::from_millis(500),
            Duration::from_millis(500),
            Duration::from_millis(500),
        );
    let request = sample_request(json!({"stream": true}));
    let err = proxy_sse(&request, &target, |_| Ok(())).unwrap_err();
    assert_eq!(err.kind, ProxyErrorKind::Upstream, "{err}");
}

#[test]
fn model_proxy_config_routes_are_independent_complete_configs_and_validated() {
    let proxy: ModelProxyConfig = serde_json::from_value(json!({
        "url": "https://root.example.com/v1/chat/completions",
        "secretName": "root-key",
        "model": "root-model",
        "inputPriceCnyPerMillionTokens": 99.0,
        "outputPriceCnyPerMillionTokens": 98.0,
        "routes": {
            "sw-alpha": {
                "url": "https://alpha.example.com/v1/chat/completions",
                "secretName": "alpha-key",
                "model": "alpha-model",
                "inputPriceCnyPerMillionTokens": 2.0,
                "outputPriceCnyPerMillionTokens": 10.0,
                "maxConcurrent": 7
            },
            "sw-beta": {
                "url": "https://beta.example.com/v1/chat/completions",
                "secretName": "beta-key",
                "model": "beta-model",
                "readTimeoutMs": 1234
            }
        }
    }))
    .expect("swarm.modelProxy.routes must parse");
    let rendered = serde_json::to_value(&proxy).unwrap();
    assert_eq!(rendered["model"], "root-model");
    assert_eq!(rendered["routes"]["sw-alpha"]["model"], "alpha-model");
    assert_eq!(rendered["routes"]["sw-alpha"]["secretName"], "alpha-key");
    assert_eq!(rendered["routes"]["sw-alpha"]["maxConcurrent"], 7);
    assert_eq!(
        rendered["routes"]["sw-alpha"]["inputPriceCnyPerMillionTokens"],
        2.0
    );
    assert_eq!(rendered["routes"]["sw-beta"]["model"], "beta-model");
    assert_eq!(rendered["routes"]["sw-beta"]["readTimeoutMs"], 1234);
    // A route is an independent full config: omitted fields take struct defaults
    // instead of inheriting the top-level proxy pricing/limits.
    assert_eq!(
        rendered["routes"]["sw-beta"]["inputPriceCnyPerMillionTokens"],
        0.0
    );
    assert_eq!(
        rendered["routes"]["sw-beta"]["outputPriceCnyPerMillionTokens"],
        0.0
    );
    assert_eq!(
        rendered["routes"]["sw-beta"]["maxConcurrent"],
        ModelProxyConfig::default().max_concurrent
    );
    let cfg = SwarmConfig {
        model_proxy: Some(proxy),
        ..SwarmConfig::default()
    };
    cfg.validate()
        .expect("valid routed model proxy config validates");

    let invalid_routes = [
        json!({"url": "http://remote.example.com/v1/chat/completions", "secretName": "bad-key", "model": "bad-model"}),
        json!({"url": "https://bad.example.com/v1/chat/completions", "secretName": "", "model": "bad-model"}),
        json!({"url": "https://bad.example.com/v1/chat/completions", "secretName": "bad-key", "model": " "}),
        json!({"url": "https://bad.example.com/v1/chat/completions", "secretName": "bad-key", "model": "bad-model", "inputPriceCnyPerMillionTokens": -1.0}),
        json!({"url": "https://bad.example.com/v1/chat/completions", "secretName": "bad-key", "model": "bad-model", "maxResponseBytes": 2_000_000}),
        json!({"url": "https://bad.example.com/v1/chat/completions", "secretName": "bad-key", "model": "bad-model", "unknown": true}),
    ];
    for bad in invalid_routes {
        let bad_rendered = bad.to_string();
        let accepted = serde_json::from_value::<ModelProxyConfig>(json!({
            "url": "https://root.example.com/v1/chat/completions",
            "secretName": "root-key",
            "model": "root-model",
            "routes": {"sw-bad": bad}
        }))
        .map(|proxy| {
            SwarmConfig {
                model_proxy: Some(proxy),
                ..SwarmConfig::default()
            }
            .validate()
            .is_ok()
        })
        .unwrap_or(false);
        assert!(
            !accepted,
            "invalid nested route must be rejected: {bad_rendered}"
        );
    }
}
