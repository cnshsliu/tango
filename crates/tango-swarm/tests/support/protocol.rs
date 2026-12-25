mod common;
use tango_swarm::protocol::*;

#[test]
fn hello_and_response_use_camel_case_json() {
    let hello = Frame::Hello(Hello {
        protocol_version: 1,
        token: "abc".into(),
        client: ClientInfo {
            name: "test".into(),
            version: "0.3.0".into(),
            pid: 7,
        },
    });
    let line = serde_json::to_string(&hello).unwrap();
    assert!(line.contains(r#""type":"hello""#));
    assert!(line.contains(r#""protocolVersion":1"#));
    assert!(line.contains(r#""client":{"name":"test""#));

    let rsp = Frame::Response(Response::ok("c-1", serde_json::json!({"ok":true})));
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&rsp).unwrap()).unwrap();
    assert_eq!(v["type"], "response");
    assert_eq!(v["ok"], true);
    assert_eq!(v["id"], "c-1");

    let err = Frame::Response(Response::err(
        "c-2",
        RpcError {
            code: ErrorCode::Busy,
            message: "busy".into(),
            details: serde_json::json!({}),
        },
    ));
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&err).unwrap()).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "BUSY");
}

#[test]
fn unknown_type_and_bad_fields_are_invalid_request() {
    let e = decode_line(br#"{"type":"wat"}"#).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidRequest);
    let e = decode_line(br#"{"type":"hello"}"#).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidRequest);
}

#[test]
fn frame_limit_rejects_line_without_newline() {
    let line = format!("{{\"type\":\"ping\",\"pad\":\"{}\"}}", "x".repeat(200));
    let err = decode_line_limited(line.as_bytes(), 50).unwrap_err();
    assert_eq!(err.code, ErrorCode::FrameTooLarge);
    assert!(decode_line_limited(line.as_bytes(), 4096).is_ok());
}

#[test]
fn unsupported_protocol_reports_supported_versions() {
    let err = negotiate_version(2).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProtocol);
    assert_eq!(err.details["supported"], serde_json::json!([1]));
    assert!(negotiate_version(1).is_ok());
}

#[test]
fn token_compare_rejects_wrong_and_empty_tokens() {
    let token = "a".repeat(64);
    assert!(constant_time_eq(token.as_bytes(), token.as_bytes()));
    assert!(!constant_time_eq(
        token.as_bytes(),
        format!("{}b", &token[1..]).as_bytes()
    ));
    assert!(!constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"short", token.as_bytes()));
}

#[test]
fn framing_round_trip_and_eof() {
    use std::io::Cursor;
    let mut buf = Vec::new();
    let f = Frame::Request(Request {
        id: "1".into(),
        method: "runtime.status".into(),
        params: serde_json::json!({}),
    });
    write_frame(&mut buf, &f, 4096).unwrap();
    let mut rd = Cursor::new(buf);
    assert!(matches!(
        read_frame(&mut rd, 4096).unwrap(),
        Some(Frame::Request(_))
    ));
    assert!(read_frame(&mut rd, 4096).unwrap().is_none());
}
