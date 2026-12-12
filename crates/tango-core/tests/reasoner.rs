//! Real one-shot CLI with two local models: only the child knows the answer.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::Command;
use std::time::Duration;

#[test]
fn cli_child() {
    if std::env::var_os("TANGO_REASONER_TEST").is_none() { return; }
    let args = ["--format", "json", "-m", "mock/fast", "solve it"];
    assert_eq!(tango_core::cli::run(args.map(String::from).to_vec(), None), 0);
}

#[test]
fn reasoner_report_reaches_parent_before_exit_and_costs_are_included() {
    let dir = std::env::temp_dir().join(format!("tango-reasoner-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let models = ["fast", "smart"].map(|name| json!({"id":format!("mock/{name}"), "provider":"mock",
        "model":name,"api":"openai-completions","apiKey":"k","baseUrl":url,"retries":0,
        "cost":{"input":if name=="smart" {2000} else {1000},"output":1000}}));
    let cfg = json!({"groups":{"smart":["mock/smart"]},"subAgents":[{"name":"reasoner","model":"smart","readonly":true}],"maxTurns":4});
    for (file, data) in [("models.json", json!(models)), ("config.json", cfg)] {
        std::fs::write(dir.join(file), data.to_string()).unwrap();
    }
    std::thread::spawn(move || {
        let mut first = true;
        for socket in listener.incoming().take(4) {
            let mut s = socket.unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut req = Vec::new();
            let mut buf = [0;8192];
            let body: Value = loop {
                let n = s.read(&mut buf).unwrap();
                if n == 0 { return; }
                req.extend_from_slice(&buf[..n]);
                let Some(i) = req.windows(4).position(|w| w == b"\r\n\r\n") else {continue};
                let len: usize = String::from_utf8_lossy(&req[..i]).lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:")?.trim().parse().ok()).unwrap();
                if req.len() >= i+4+len {break serde_json::from_slice(&req[i+4..i+4+len]).unwrap();}
            };
            let (delta, finish) = if body["model"] == "smart" {
                (json!({"content":"report-724"}), "stop")
            } else if first {
                first = false;
                let args = json!({"agent":"reasoner","description":"diagnosis","prompt":"find cause","background":true}).to_string();
                (json!({"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"task","arguments":args}}]}), "tool_calls")
            } else {
                let received = body["messages"].as_array().unwrap().iter().any(|m| m["role"]=="tool" && m["content"].to_string().contains("report-724"));
                (json!({"content":if received {"consumed-report"} else {"missing-report"}}), "stop")
            };
            let chunk = json!({"choices":[{"delta":delta,"finish_reason":finish}],"usage":{"prompt_tokens":10,"completion_tokens":2}});
            let data = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = write!(s,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len());
        }
    });
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear().env("HOME", &dir).env("TANGO_HOME", &dir).env("TANGO_REASONER_TEST", "1")
        .env("NO_PROXY", "127.0.0.1,localhost").current_dir(&dir);
    for key in ["PATH", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Some(v) = std::env::var_os(key) {cmd.env(key, v);}
    }
    let out = cmd.args(["--exact","cli_child","--nocapture"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let frames: Vec<Value> = stdout.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(out.status.success() && frames.iter().any(|v| v["text"]=="consumed-report"), "{stdout}");
    let done = frames.last().unwrap();
    assert_eq!(done["steps"], 2);
    assert_eq!(done["usage"]["input"], 30, "{stdout}");
    assert_eq!(done["usage"]["output"], 6);
    assert!((done["costUsd"].as_f64().unwrap()-0.046).abs()<1e-8, "{stdout}");
    // main/sub breakdown: parent turn_end is on main, background reasoner task_done is on sub
    assert_eq!(done["mainUsage"]["input"], 20, "{stdout}");
    assert_eq!(done["mainUsage"]["output"], 4, "{stdout}");
    assert_eq!(done["subAgentUsage"]["input"], 10, "{stdout}");
    assert_eq!(done["subAgentUsage"]["output"], 2, "{stdout}");
    assert!((done["mainCostUsd"].as_f64().unwrap()-0.024).abs()<1e-8, "{stdout}");
    assert!((done["subAgentCostUsd"].as_f64().unwrap()-0.022).abs()<1e-8, "{stdout}");
    let _ = std::fs::remove_dir_all(dir);
}