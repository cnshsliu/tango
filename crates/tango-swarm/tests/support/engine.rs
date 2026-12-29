mod common;
use common::{wait_until, TestRoot};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};
use tango_swarm::client::StreamItem;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions, SubscriptionLimits};
use tango_swarm::paths::SwarmRoot;

fn start(tag: &str) -> (TestRoot, SwarmRoot, RunningServer) {
    let t = TestRoot::new(tag);
    let root = SwarmRoot::at(&t.path);
    let srv = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    (t, root, srv)
}

pub fn stop(root: &SwarmRoot, srv: RunningServer) {
    // The server reaps a just-closed connection asynchronously; retry briefly
    // when max_connections=1 so shutdown does not race that cleanup.
    let deadline = Instant::now() + Duration::from_secs(2);
    let c = loop {
        match tango_swarm::client::Client::connect_local(root) {
            Ok(client) => break client,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("connect for shutdown failed: {error:?}"),
        }
    };
    let _ = c.request("runtime.shutdown", serde_json::json!({}));
    srv.wait().unwrap();
}

#[test]
fn subscribe_from_head_gets_only_new_events_and_status_counts_subscriptions() {
    let (_t, root, srv) = start("sub-head");
    srv.emit_event("test.old", serde_json::json!({"n": 0})).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(None, None).unwrap();
    assert_eq!(sub.replay_through_seq(), 1);
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 1);
    srv.emit_event("test.new", serde_json::json!({"n": 1})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => {
            assert_eq!(e.kind, "test.new");
            assert_eq!(e.seq, 2);
            assert_eq!(sub.last_seq(), 2);
            assert_eq!(e.subscription_id, sub.subscription_id());
        }
        other => panic!("expected event, got {other:?}"),
    }
    let unsub = c
        .request(
            "events.unsubscribe",
            serde_json::json!({"subscriptionId": sub.subscription_id()}),
        )
        .unwrap();
    assert_eq!(unsub, serde_json::json!({}));
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 0);
    stop(&root, srv);
}

#[test]
fn subscribe_with_after_seq_replays_then_switches_to_live_without_gap() {
    let (_t, root, srv) = start("sub-replay");
    for n in 1..=3 {
        srv.emit_event("test.e", serde_json::json!({"n": n})).unwrap();
    }
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    assert_eq!(sub.replay_through_seq(), 3);
    let mut got = Vec::new();
    for _ in 0..3 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => got.push(e.seq),
            other => panic!("expected replay event, got {other:?}"),
        }
    }
    srv.emit_event("test.e", serde_json::json!({"n": 4})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => got.push(e.seq),
        other => panic!("expected live event, got {other:?}"),
    }
    assert_eq!(got, vec![1, 2, 3, 4]);
    drop(sub);
    drop(c);
    stop(&root, srv);
}

#[test]
fn filtered_subscription_replays_only_matching_kinds_but_reports_global_cursor() {
    let (_t, root, srv) = start("sub-filter");
    srv.emit_event("task.created", serde_json::json!({})).unwrap();
    srv.emit_event("object.put", serde_json::json!({})).unwrap();
    srv.emit_event("task.updated", serde_json::json!({})).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let filter = vec!["task.".to_string()];
    let mut sub = c.subscribe(Some(0), Some(&filter)).unwrap();
    assert_eq!(sub.replay_through_seq(), 3);
    let mut kinds = Vec::new();
    for _ in 0..2 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => kinds.push((e.kind, e.seq)),
            other => panic!("expected event, got {other:?}"),
        }
    }
    assert_eq!(
        kinds,
        vec![("task.created".into(), 1), ("task.updated".into(), 3)]
    );
    srv.emit_event("object.put", serde_json::json!({})).unwrap();
    srv.emit_event("task.done", serde_json::json!({})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => assert_eq!((e.kind.as_str(), e.seq), ("task.done", 5)),
        other => panic!("expected task.done, got {other:?}"),
    }
    stop(&root, srv);
}

#[test]
fn empty_kinds_filter_matches_all_events() {
    let (_t, root, srv) = start("sub-empty-kinds");
    srv.emit_event("a.one", serde_json::json!({"n": 1})).unwrap();
    srv.emit_event("b.two", serde_json::json!({"n": 2})).unwrap();
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let empty: Vec<String> = Vec::new();
    let mut sub = c.subscribe(Some(0), Some(&empty)).unwrap();
    assert_eq!(sub.replay_through_seq(), 2);
    let mut seqs = Vec::new();
    for _ in 0..2 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => seqs.push(e.seq),
            other => panic!("expected event, got {other:?}"),
        }
    }
    assert_eq!(seqs, vec![1, 2]);
    srv.emit_event("c.three", serde_json::json!({"n": 3})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => assert_eq!(e.seq, 3),
        other => panic!("expected live event, got {other:?}"),
    }
    stop(&root, srv);
}

#[test]
fn concurrent_emit_and_subscribe_has_no_gaps_or_duplicates() {
    let (_t, root, srv) = start("sub-race");
    for n in 0..20 {
        srv.emit_event("seed", serde_json::json!({"n": n})).unwrap();
    }
    let srv = std::sync::Arc::new(srv);
    let writer = std::thread::spawn({
        let srv = srv.clone();
        move || {
            for n in 0..100 {
                srv.emit_event("race", serde_json::json!({"n": n})).unwrap();
            }
        }
    });
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    let target = 120u64;
    let mut seqs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while (seqs.last().copied().unwrap_or(0)) < target && Instant::now() < deadline {
        match sub.next(Duration::from_millis(500)).unwrap() {
            StreamItem::Event(e) => seqs.push(e.seq),
            StreamItem::Timeout => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    writer.join().unwrap();
    assert_eq!(seqs, (1..=target).collect::<Vec<_>>());
    drop(sub);
    drop(c);
    let srv = std::sync::Arc::try_unwrap(srv).ok().unwrap();
    stop(&root, srv);
}

#[test]
fn slow_subscriber_is_cut_off_with_lag_and_can_resume_from_cursor() {
    let t = TestRoot::new("sub-lag");
    let root = SwarmRoot::at(&t.path);
    let mut opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    opts.subscription_limits = SubscriptionLimits {
        max_frames: 4,
        max_bytes: 1_500_000,
    };
    let srv = RunningServer::start(opts).unwrap();
    for n in 0..2 {
        srv.emit_event("pre", serde_json::json!({"n": n})).unwrap();
    }
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    // Do not read; fill the OS send buffer and the bounded subscription queue.
    let big = "x".repeat(240 * 1024);
    for n in 0..60 {
        srv.emit_event("big", serde_json::json!({"n": n, "blob": big}))
            .unwrap();
    }
    let mut received = Vec::new();
    let mut closed = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while closed.is_none() && Instant::now() < deadline {
        match sub.next(Duration::from_millis(500)).unwrap() {
            StreamItem::Event(e) => received.push(e.seq),
            StreamItem::Closed(c) => closed = Some(c),
            StreamItem::Timeout => {}
            StreamItem::EndOfStream => break,
        }
    }
    let closed = closed.expect("slow subscriber must receive stream_closed(lag)");
    assert_eq!(closed.reason, "lag");
    assert_eq!(closed.subscription_id, sub.subscription_id());
    let cursor = closed
        .last_delivered_seq
        .max(received.last().copied().unwrap_or(0));
    assert!(received.iter().all(|s| *s <= cursor));
    // Resume from cursor on a fresh connection and make sure no gaps remain up to head.
    let c2 = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub2 = c2.subscribe(Some(cursor), None).unwrap();
    let mut resumed = Vec::new();
    let head = {
        let st = c2.request("runtime.status", serde_json::json!({})).unwrap();
        st["lastEventSeq"].as_u64().unwrap()
    };
    while resumed.last().copied().unwrap_or(cursor) < head {
        match sub2.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => resumed.push(e.seq),
            other => panic!("unexpected {other:?}"),
        }
    }
    let all: Vec<u64> = received.into_iter().chain(resumed).collect();
    for pair in all.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "gap in {all:?}");
    }
    assert_eq!(*all.last().unwrap(), head);
    stop(&root, srv);
}

#[test]
fn replay_longer_than_live_queue_limit_streams_deterministically() {
    let t = TestRoot::new("sub-replay-long");
    let root = SwarmRoot::at(&t.path);
    let mut opts = ServerOptions::new(root.clone(), SwarmConfig::default());
    opts.subscription_limits = SubscriptionLimits {
        max_frames: 2,
        max_bytes: 1_000_000,
    };
    let srv = RunningServer::start(opts).unwrap();
    for n in 0..5 {
        srv.emit_event("e", serde_json::json!({"n": n})).unwrap();
    }
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(0), None).unwrap();
    assert_eq!(sub.replay_through_seq(), 5);
    let mut seqs = Vec::new();
    for _ in 0..5 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => seqs.push(e.seq),
            other => panic!("expected replay event, got {other:?}"),
        }
    }
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    // Live backlog is still bounded: emitting more than `max_frames` events
    // without reading ends the stream with lag.
    let big = "y".repeat(240 * 1024);
    for n in 0..60 {
        srv.emit_event("live", serde_json::json!({"n": n, "blob": big}))
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut closed = None;
    while closed.is_none() && Instant::now() < deadline {
        match sub.next(Duration::from_millis(300)).unwrap() {
            StreamItem::Event(_) => {}
            StreamItem::Closed(c) => closed = Some(c),
            StreamItem::Timeout => {}
            StreamItem::EndOfStream => break,
        }
    }
    let closed = closed.expect("live overflow must close with lag");
    assert_eq!(closed.reason, "lag");
    stop(&root, srv);
}

#[test]
fn invalid_subscribe_params_are_rejected_without_registering_subscription() {
    let (_t, root, srv) = start("sub-invalid");
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    for params in [
        serde_json::json!({"afterSeq": -1}),
        serde_json::json!({"afterSeq": "1"}),
        serde_json::json!({"afterSeq": 1.5}),
        serde_json::json!({"kinds": "task."}),
        serde_json::json!({"kinds": [""]}),
        serde_json::json!({"kinds": [1]}),
    ] {
        let err = c
            .request("events.subscribe", params.clone())
            .expect_err(&format!("params {params} must fail"));
        assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    }
    let err = c
        .request("events.unsubscribe", serde_json::json!({"subscriptionId": 5}))
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
    let err = c
        .request(
            "events.unsubscribe",
            serde_json::json!({"subscriptionId": "s-nope"}),
        )
        .unwrap_err();
    assert_eq!(err.code, tango_swarm::protocol::ErrorCode::NotFound);
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 0);
    stop(&root, srv);
}

#[test]
fn subscriptions_get_unique_ids_and_unsubscribe_keeps_connections_alive() {
    let (_t, root, srv) = start("sub-unique");
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub_a = c.subscribe(None, None).unwrap();
    let mut sub_b = c.subscribe(None, None).unwrap();
    assert_ne!(sub_a.subscription_id(), sub_b.subscription_id());
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 2);

    c.request(
        "events.unsubscribe",
        serde_json::json!({"subscriptionId": sub_a.subscription_id()}),
    )
    .unwrap();
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 1);

    // The unsubscribed subscription's connection stays open and sends nothing.
    match sub_a.next(Duration::from_millis(200)).unwrap() {
        StreamItem::Timeout => {}
        other => panic!("unsubscribed stream must stay idle, got {other:?}"),
    }
    // Only the remaining subscription receives the event.
    srv.emit_event("test.one", serde_json::json!({})).unwrap();
    match sub_b.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => assert_eq!(e.seq, 1),
        other => panic!("expected event on remaining subscription, got {other:?}"),
    }
    match sub_a.next(Duration::from_millis(200)).unwrap() {
        StreamItem::Timeout => {}
        other => panic!("unsubscribed stream must not receive events, got {other:?}"),
    }
    stop(&root, srv);
}

#[test]
fn disconnecting_client_cleans_up_subscriptions_and_counter() {
    let (_t, root, srv) = start("sub-disconnect");
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let sub = c.subscribe(None, None).unwrap();
    let status = c.request("runtime.status", serde_json::json!({})).unwrap();
    assert_eq!(status["activeSubscriptions"], 1);
    drop(sub);
    assert!(
        wait_until(
            || {
                c.request("runtime.status", serde_json::json!({}))
                    .map(|s| s["activeSubscriptions"] == 0)
                    .unwrap_or(false)
            },
            Duration::from_secs(5)
        ),
        "disconnected subscription must be cleaned up"
    );
    stop(&root, srv);
}

#[test]
fn shutdown_notifies_subscribers_with_stream_closed_shutdown() {
    let (_t, root, srv) = start("sub-shutdown");
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(None, None).unwrap();
    srv.emit_event("test.before", serde_json::json!({})).unwrap();
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Event(e) => assert_eq!(e.seq, 1),
        other => panic!("expected event, got {other:?}"),
    }
    let shutdown = c
        .request("runtime.shutdown", serde_json::json!({"graceMs": 3000}))
        .unwrap();
    assert_eq!(shutdown["accepted"], true);
    match sub.next(Duration::from_secs(2)).unwrap() {
        StreamItem::Closed(closed) => {
            assert_eq!(closed.reason, "shutdown");
            assert_eq!(closed.last_delivered_seq, 1);
        }
        other => panic!("expected stream_closed(shutdown), got {other:?}"),
    }
    srv.wait().unwrap();
}

#[test]
fn connection_limit_and_frame_limit_return_structured_errors() {
    use tango_swarm::ipc::connect;
    use tango_swarm::protocol::*;
    let t = TestRoot::new("engine-limits");
    let root = SwarmRoot::at(&t.path);
    let mut cfg = SwarmConfig::default();
    cfg.max_connections = 1;
    cfg.max_frame_bytes = 4096;
    let srv = RunningServer::start(ServerOptions::new(root.clone(), cfg)).unwrap();
    let first = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut second = connect(&root.endpoint(), Duration::from_secs(2)).unwrap();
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
        third
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        third.write_all(hello.as_bytes()).unwrap();
        third.flush().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&mut third)
            .read_line(&mut line)
            .unwrap();
        match decode_line(line.trim_end().as_bytes()).unwrap() {
            Frame::Error(e) if e.code == ErrorCode::FrameTooLarge => break,
            Frame::Error(e) if e.code == ErrorCode::Busy && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            other => panic!("expected FRAME_TOO_LARGE, got {other:?}"),
        }
    }
    stop(&root, srv);
}

#[test]
fn subscription_cursor_resumes_gap_free_across_runtime_restart() {
    let (_t, root, srv) = start("sub-restart-cursor");
    for n in 1..=3 {
        srv.emit_event("before.restart", serde_json::json!({"n": n})).unwrap();
    }
    let c = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut sub = c.subscribe(Some(1), None).unwrap();
    let mut before = Vec::new();
    for _ in 0..2 {
        match sub.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => before.push(e.seq),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(before, vec![2, 3]);
    drop(sub);
    drop(c);
    stop(&root, srv);

    // A fresh Runtime keeps the durable event log, so a cursor from the old process resumes
    // at the next sequence without replaying duplicates or skipping events.
    let srv2 = RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    srv2.emit_event("after.restart", serde_json::json!({"n": 4})).unwrap();
    let c2 = tango_swarm::client::Client::connect_local(&root).unwrap();
    let mut resumed = c2.subscribe(Some(*before.last().unwrap()), None).unwrap();
    let head = c2
        .request("runtime.status", serde_json::json!({}))
        .unwrap()["lastEventSeq"]
        .as_u64()
        .unwrap();
    let mut after = Vec::new();
    while after.last().copied().unwrap_or(*before.last().unwrap()) < head {
        match resumed.next(Duration::from_secs(2)).unwrap() {
            StreamItem::Event(e) => after.push(e.seq),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(after, (4..=head).collect::<Vec<_>>());
    stop(&root, srv2);
}
