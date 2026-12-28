//! Native headless transport for the Tango Swarm runtime (`TANGO_SWARM_MODEL_STDIO=1`).
//! The synthetic `swarm/runtime` model speaks a one-line request / one-line response protocol
//! over stdout/stdin: no credential lookup, no HTTP, no retries and no fallback.
use crate::transport::{Request, StreamFail};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MODEL_ID: &str = "swarm/runtime";
pub const PREFIX: &str = "TANGO_MODEL_V1 ";
/// Upper bound for one response line on stdin (2 MiB).
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Whether this process should route every model call through the swarm stdio protocol.
pub fn enabled() -> bool {
    std::env::var("TANGO_SWARM_MODEL_STDIO").ok().as_deref() == Some("1")
}

/// The synthetic model spec. It is constructed in memory only — no catalog or key file is
/// consulted. `apiKey` is a non-secret literal dummy so the ordinary spec shape stays intact;
/// the stdio path never resolves or sends it.
pub fn spec() -> Value {
    json!({
        "id": MODEL_ID,
        "provider": "swarm",
        "platform": "Swarm",
        "model": MODEL_ID,
        "api": "openai-completions",
        "baseUrl": "stdio://swarm-runtime/v1",
        "apiKey": "swarm-runtime-no-key",
        "contextWindow": 1000000,
        "maxTokens": 32768,
        "cost": {"input": 0, "output": 0},
        "retries": 0
    })
}

fn fail(message: String) -> StreamFail {
    // Every stdio failure is terminal: retry class "no" and no reason means no retry/fallback.
    StreamFail {
        message,
        retry: "no",
        reason: String::new(),
        blocked: None,
        aborted: false,
        started: false,
    }
}

fn aborted() -> StreamFail {
    StreamFail {
        message: "aborted".into(),
        retry: "no",
        reason: String::new(),
        blocked: None,
        aborted: true,
        started: false,
    }
}

/// The exact error shown when anything asks for a model other than [`MODEL_ID`] while stdio
/// mode is active.
pub fn refusal_message(model: &str) -> String {
    format!(
        "model \"{model}\" refused: TANGO_SWARM_MODEL_STDIO=1 only allows {MODEL_ID}"
    )
}

fn refused(model: &str) -> StreamFail {
    fail(refusal_message(model))
}

/// Read one newline-terminated line, refusing anything longer than `max` bytes (the bound
/// includes the newline). EOF before any byte is an error.
fn read_bounded_line<R: BufRead>(input: &mut R, max: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let available = input
            .fill_buf()
            .map_err(|e| format!("model stdio: cannot read stdin: {e}"))?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len() + take > max {
                return Err(format!(
                    "model stdio: response line exceeds {max} bytes"
                ));
            }
            out.extend_from_slice(&available[..take]);
            input.consume(take);
            return Ok(out);
        }
        let len = available.len();
        if out.len() + len > max {
            return Err(format!(
                "model stdio: response line exceeds {max} bytes"
            ));
        }
        out.extend_from_slice(available);
        input.consume(len);
    }
    if out.is_empty() {
        return Err("model stdio: expected one JSON line on stdin, got EOF".into());
    }
    Ok(out)
}

/// Build the OpenAI chat-completions request body pinned to `swarm/runtime` with streaming on.
fn request_body(req: &Value) -> Value {
    let spec = spec();
    let mut body = crate::openai::request_body(&spec, req);
    body["model"] = json!(MODEL_ID);
    body["stream"] = json!(true);
    body
}

/// Fold a buffered SSE body through the existing OpenAI folder, emitting events as before and
/// returning the final assistant message. Any API error is terminal (no retry).
fn fold_sse(
    spec: &Value,
    sse: &str,
    abort: &AtomicBool,
    on_event: &mut dyn FnMut(&Value),
) -> Result<Value, StreamFail> {
    let mut folder = crate::openai::Folder::new(spec);
    for data in crate::openai::sse_data(sse) {
        if abort.load(Ordering::Relaxed) {
            return Err(aborted());
        }
        match folder.feed(&data) {
            Ok(events) => {
                for ev in events {
                    on_event(&ev);
                }
            }
            Err(message) => {
                let mut f = fail(message);
                if let Some((_, _, blocked)) = &folder.api_error {
                    f.blocked = blocked.clone();
                }
                return Err(f);
            }
        }
        if folder.ended {
            break;
        }
    }
    if abort.load(Ordering::Relaxed) {
        return Err(aborted());
    }
    Ok(folder.finish())
}

/// One complete model exchange over the supplied streams. Writes one `TANGO_MODEL_V1 ` line,
/// flushes, then reads one bounded response line and folds it. Used directly by tests and by
/// [`stream`] with the process stdin/stdout.
pub fn exchange<R: BufRead, W: Write>(
    spec: &Value,
    req: &Value,
    abort: &AtomicBool,
    on_event: &mut dyn FnMut(&Value),
    input: &mut R,
    output: &mut W,
) -> Result<Value, StreamFail> {
    let model = spec["id"].as_str().unwrap_or("");
    if model != MODEL_ID {
        return Err(refused(model));
    }
    if crate::registry::adapter_for(spec).ok() != Some("openai") {
        return Err(fail(format!(
            "{MODEL_ID}: stdio mode requires the OpenAI chat-completions adapter"
        )));
    }
    if abort.load(Ordering::Relaxed) {
        return Err(aborted());
    }
    let body = request_body(req);
    let encoded = serde_json::to_string(&body)
        .map_err(|e| fail(format!("{MODEL_ID}: cannot encode request: {e}")))?;
    let line = format!("{PREFIX}{encoded}\n");
    output
        .write_all(line.as_bytes())
        .and_then(|_| output.flush())
        .map_err(|e| fail(format!("{MODEL_ID}: cannot write model request: {e}")))?;

    let raw = read_bounded_line(input, MAX_RESPONSE_BYTES).map_err(fail)?;
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim_end_matches(['\r', '\n']);
    let envelope: Value = serde_json::from_str(trimmed).map_err(|e| {
        fail(format!(
            "{MODEL_ID}: malformed model response JSON: {e}"
        ))
    })?;
    if let Some(err) = envelope.get("error").filter(|v| !v.is_null()) {
        let message = err
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| err.to_string());
        return Err(fail(format!("{MODEL_ID}: {message}")));
    }
    let Some(sse) = envelope.get("sse").and_then(Value::as_str) else {
        return Err(fail(format!(
            "{MODEL_ID}: model response must be {{\"sse\":\"...\"}} or {{\"error\":\"...\"}}"
        )));
    };
    let synthetic = self::spec();
    fold_sse(&synthetic, sse, abort, on_event)
}

/// Route a model stream through the swarm stdio protocol. Called by [`crate::transport::stream`]
/// whenever `TANGO_SWARM_MODEL_STDIO=1`; every failure is terminal and retries are bypassed.
pub fn stream(
    r: &Request,
    on_event: &mut dyn FnMut(&Value),
) -> Result<Value, StreamFail> {
    if r.spec["id"].as_str().unwrap_or("") != MODEL_ID {
        return Err(refused(r.spec["id"].as_str().unwrap_or("?")));
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = BufReader::new(stdin.lock());
    let mut output = stdout.lock();
    exchange(r.spec, r.req, r.abort.as_ref(), on_event, &mut input, &mut output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sse_envelope(sse: &str) -> String {
        json!({"sse": sse}).to_string() + "\n"
    }

    fn abort_false() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    use std::sync::Arc;

    struct FlushVec {
        bytes: Vec<u8>,
        flushes: usize,
    }
    impl Write for FlushVec {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn synthetic_spec_is_self_contained() {
        let s = spec();
        assert_eq!(s["id"], MODEL_ID);
        assert_eq!(s["model"], MODEL_ID);
        assert_eq!(s["api"], "openai-completions");
        assert_eq!(s["retries"], 0);
        assert_eq!(s["cost"]["input"], 0);
        let key = s["apiKey"].as_str().unwrap();
        assert!(!key.is_empty());
        assert!(
            crate::config::key_env_name(&s).is_none(),
            "dummy apiKey must be a literal, not an env-var name"
        );
    }

    #[test]
    fn request_line_is_compact_pinned_and_flushed() {
        let s = spec();
        let req = json!({"system":"sys","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}],"tools":[]});
        let response = sse_envelope(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        );
        let mut input = Cursor::new(response.into_bytes());
        let mut output = FlushVec { bytes: vec![], flushes: 0 };
        let abort = abort_false();
        let mut events = vec![];
        let msg = exchange(&s, &req, &abort, &mut |e| events.push(e.clone()), &mut input, &mut output)
            .unwrap();
        assert_eq!(msg["content"][0]["text"], "ok");
        assert!(output.flushes >= 1, "request line must be flushed");
        let text = String::from_utf8(output.bytes).unwrap();
        assert_eq!(text.matches('\n').count(), 1);
        let body_raw = text.strip_prefix(PREFIX).unwrap().trim_end_matches('\n');
        let body: Value = serde_json::from_str(body_raw).unwrap();
        assert_eq!(body["model"], MODEL_ID);
        assert_eq!(body["stream"], true);
        assert!(body["messages"].to_string().contains("hi"));
        assert_eq!(
            body_raw,
            serde_json::to_string(&body).unwrap(),
            "request JSON must be compact"
        );
        assert!(!body_raw.contains("\": "), "compact JSON has no spaces after colons");
    }

    #[test]
    fn folds_buffered_sse_through_existing_openai_machinery() {
        let s = spec();
        let response = sse_envelope(concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\",\"content\":\"hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n"
        ));
        let mut input = Cursor::new(response.into_bytes());
        let mut output = Vec::new();
        let abort = abort_false();
        let mut events: Vec<Value> = vec![];
        let msg = exchange(&s, &json!({}), &abort, &mut |e| events.push(e.clone()), &mut input, &mut output)
            .unwrap();
        assert!(events.iter().any(|e| e["type"] == "thinking" && e["delta"] == "think"));
        assert!(events.iter().any(|e| e["type"] == "text" && e["delta"] == "hello"));
        assert!(events.iter().any(|e| e["type"] == "text" && e["delta"] == " world"));
        assert_eq!(msg["role"], "assistant");
        assert_eq!(msg["stopReason"], "stop");
        assert_eq!(msg["model"], MODEL_ID);
        assert_eq!(msg["usage"]["input"], 11);
        assert_eq!(msg["usage"]["output"], 4);
        assert!(msg["content"].as_array().unwrap().iter().any(|b| b["type"] == "text" && b["text"] == "hello world"));
    }

    #[test]
    fn error_envelope_is_terminal_and_not_retryable() {
        let s = spec();
        let mut input = Cursor::new(b"{\"error\":\"upstream exploded\"}\n".to_vec());
        let mut output = Vec::new();
        let abort = abort_false();
        let err = exchange(&s, &json!({}), &abort, &mut |_| {}, &mut input, &mut output)
            .unwrap_err();
        assert!(err.message.contains("upstream exploded"), "{}", err.message);
        assert_eq!(err.retry, "no");
        assert!(err.reason.is_empty());
        assert!(!err.started);
    }

    #[test]
    fn oversized_and_malformed_responses_are_rejected() {
        let s = spec();
        let abort = abort_false();
        let big = format!("{{\"sse\":\"{}\"}}\n", "x".repeat(MAX_RESPONSE_BYTES + 1));
        let mut input = Cursor::new(big.into_bytes());
        let mut output = Vec::new();
        let err = exchange(&s, &json!({}), &abort, &mut |_| {}, &mut input, &mut output)
            .unwrap_err();
        assert!(err.message.contains("exceeds"), "{}", err.message);
        assert_eq!(err.retry, "no");

        for body in ["{}\n", "not json\n", "{\"error\":123}\n"] {
            let mut input = Cursor::new(body.as_bytes().to_vec());
            let mut output = Vec::new();
            let res = exchange(&s, &json!({}), &abort, &mut |_| {}, &mut input, &mut output);
            assert!(res.is_err(), "body {body:?} must fail");
            let err = res.unwrap_err();
            assert_eq!(err.retry, "no");
            assert!(err.reason.is_empty());
        }
    }

    #[test]
    fn refuses_non_swarm_specs_without_touching_streams() {
        let s = json!({"id":"other/model","api":"openai-completions","apiKey":"K","baseUrl":"https://example.invalid/v1"});
        let mut input = Cursor::new(b"{}\n".to_vec());
        let mut output = Vec::new();
        let abort = abort_false();
        let err = exchange(&s, &json!({}), &abort, &mut |_| {}, &mut input, &mut output)
            .unwrap_err();
        assert!(err.message.contains("refused"), "{}", err.message);
        assert!(err.message.contains(MODEL_ID), "{}", err.message);
        assert!(output.is_empty(), "no request line may be written for another model");
    }

    #[test]
    fn config_injects_only_the_synthetic_model_and_refuses_others() {
        let _guard = crate::ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let prev_flag = std::env::var_os("TANGO_SWARM_MODEL_STDIO");
        let prev_home = std::env::var_os("TANGO_HOME");
        let dir = std::env::temp_dir().join(format!("tango-swarm-stdio-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("TANGO_HOME", &dir);
        std::fs::write(dir.join("models.json"), r#"[{"id":"other/model","api":"openai-completions","apiKey":"k","baseUrl":"http://127.0.0.1:1/v1"}]"#).unwrap();
        std::env::set_var("TANGO_SWARM_MODEL_STDIO", "1");
        let models = crate::config::try_load_models().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], MODEL_ID);
        let cfg = json!({"model":"other/model","groups":{"fast":["other/model"]}});
        assert_eq!(crate::config::pick_model(&models, &cfg, None).unwrap()["id"], MODEL_ID);
        let err = crate::config::pick_model(&models, &cfg, Some("other/model")).unwrap_err();
        assert!(err.contains("refused") && err.contains(MODEL_ID), "{err}");
        let err = crate::config::pick_model_with_catalogs(&cfg, Some("other/model")).unwrap_err();
        assert!(err.contains("refused"), "{err}");

        // transport-level refusal also short-circuits before any key lookup or HTTP
        let bad = json!({"id":"other/model","api":"openai-completions","apiKey":"NOPE_KEY","baseUrl":"http://127.0.0.1:1/v1"});
        let abort = abort_false();
        let r = Request { spec: &bad, req: &json!({}), retries: None, abort };
        let err = crate::transport::stream(&r, &mut |_| {}, &mut |_| {}).unwrap_err();
        assert!(err.message.contains("refused"), "{}", err.message);
        assert_eq!(err.retry, "no");

        match prev_flag {
            Some(v) => std::env::set_var("TANGO_SWARM_MODEL_STDIO", v),
            None => std::env::remove_var("TANGO_SWARM_MODEL_STDIO"),
        }
        match prev_home {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Real CLI headless child, invoked with `--exact` by the tests below.
    #[test]
    fn cli_child() {
        if std::env::var_os("TANGO_SWARM_STDIO_CHILD").is_none() {
            return;
        }
        let model = std::env::var("TANGO_SWARM_STDIO_CHILD_MODEL")
            .unwrap_or_else(|_| MODEL_ID.to_string());
        let code = crate::cli::run(
            vec![
                "--format".into(),
                "json".into(),
                "--yes".into(),
                "--model".into(),
                model,
                "hello from test".into(),
            ],
            None,
        );
        std::process::exit(code);
    }

    struct ChildRun {
        code: i32,
        requests: Vec<(String, Value)>,
        frames: Vec<Value>,
        lines: Vec<String>,
        stderr: String,
    }

    fn run_child(child_model: Option<&str>, response: &str) -> ChildRun {
        use std::process::{Command, Stdio};
        use std::time::Duration;
        // Success and error cases both use the default model and may run in
        // parallel. Never remove another child's current directory or HOME.
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tango-swarm-stdio-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "swarm_model_stdio::tests::cli_child",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", &dir)
        .env("TANGO_HOME", &dir)
        .env("TANGO_SWARM_STDIO_CHILD", "1")
        .env("TANGO_SWARM_MODEL_STDIO", "1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .current_dir(&dir);
        if let Some(m) = child_model {
            cmd.env("TANGO_SWARM_STDIO_CHILD_MODEL", m);
        }
        for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            // Written BEFORE the model request exists: if the CLI consumes stdin early, the
            // model call will see EOF and the run fails.
            stdin.write_all(response.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
            stdin.flush().unwrap();
        }
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap_or_default();
                if tx.send(Some(line)).is_err() {
                    return;
                }
            }
            let _ = tx.send(None);
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut s = String::new();
            use std::io::Read;
            let mut r = BufReader::new(stderr);
            let _ = r.read_to_string(&mut s);
            s
        });
        let mut lines = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => break,
                Err(_) => {
                    let _ = child.kill();
                    panic!("child did not finish in 30s; lines: {lines:?}");
                }
            }
        }
        let status = child.wait().unwrap();
        let stderr = stderr_thread.join().unwrap();
        let mut requests = Vec::new();
        let mut frames = Vec::new();
        for line in &lines {
            if let Some(raw) = line.strip_prefix(PREFIX) {
                let parsed: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
                requests.push((raw.to_string(), parsed));
            } else if let Ok(v) = serde_json::from_str::<Value>(line) {
                if v["type"].is_string() {
                    frames.push(v);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        ChildRun {
            code: status.code().unwrap_or(-1),
            requests,
            frames,
            lines,
            stderr,
        }
    }

    #[test]
    fn headless_cli_runs_one_stdio_round_trip_and_never_preconsumes_stdin() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello-from-swarm\"},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        let r = run_child(None, &sse_envelope(sse));
        assert_eq!(r.code, 0, "lines: {:?}\nstderr: {}", r.lines, r.stderr);
        assert_eq!(r.requests.len(), 1, "one model call expected: {:?}", r.requests);
        let (raw, body) = &r.requests[0];
        assert_eq!(body["model"], MODEL_ID);
        assert_eq!(body["stream"], true);
        assert!(body["messages"].to_string().contains("hello from test"));
        assert_eq!(raw, &serde_json::to_string(body).unwrap());
        assert!(
            r.frames.iter().any(|f| f["type"] == "text" && f["text"] == "hello-from-swarm"),
            "frames: {:?}",
            r.frames
        );
        let done = r.frames.iter().find(|f| f["type"] == "done").expect("done frame");
        assert_eq!(done["stopReason"], "stop");
    }

    #[test]
    fn headless_cli_refuses_other_models_before_any_model_call() {
        let r = run_child(Some("openai/gpt-5"), "{\"error\":\"must not be called\"}\n");
        assert_ne!(r.code, 0);
        assert!(r.requests.is_empty(), "no request may go out: {:?}", r.requests);
        let all = format!("{}{}", r.lines.join("\n"), r.stderr);
        assert!(
            all.contains("refused") && all.contains(MODEL_ID),
            "expected refusal naming {MODEL_ID}, got: {all}"
        );
    }

    #[test]
    fn headless_cli_does_not_retry_a_model_error() {
        let r = run_child(None, "{\"error\":\"model died\"}\n");
        assert_ne!(r.code, 0);
        assert_eq!(r.requests.len(), 1, "error must not be retried: {:?}", r.requests);
        assert!(
            r.frames.iter().any(|f| f["type"] == "error" && f["message"].as_str().unwrap_or("").contains("model died"))
                || r.frames.iter().any(|f| f["type"] == "done" && f["stopReason"] == "error"),
            "frames: {:?}",
            r.frames
        );
    }
}
