//! JSON-line driver for provider-layer parity (parity/leaf-providers.mjs).
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::{cost, openai, reasoning};

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let v = match req["op"].as_str().unwrap_or("") {
            "usage" => openai::parse_usage(&req["u"]),
            "args" => openai::parse_args(req["raw"].as_str().unwrap_or("")),
            "args_object" => openai::args_object(&req["input"]),
            "messages" => json!(openai::to_openai_messages(
                req["system"].as_str().unwrap_or(""),
                req["messages"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]),
                req["systemRole"].as_str().unwrap_or("system")
            )),
            "stream" => {
                match openai::stream_events(&req["spec"], req["body"].as_str().unwrap_or("")) {
                    Ok((events, message)) => json!({"events":events,"message":message}),
                    Err(e) => json!({"error":e}),
                }
            }
            "efforts" => json!(reasoning::efforts_for(&req["spec"])),
            "openai_effort" => reasoning::openai_effort(
                req["model"].as_str().unwrap_or(""),
                req["baseUrl"].as_str().unwrap_or(""),
                req["level"].as_str().unwrap_or(""),
            ),
            "anthropic_effort" => reasoning::anthropic_effort(
                req["model"].as_str().unwrap_or(""),
                req["level"].as_str().unwrap_or(""),
                req["maxTokens"].as_u64().unwrap_or(8192),
            ),
            "cost" => json!(cost::cost_usd(&req["spec"], &req["usage"])),
            other => json!({"error": format!("bad op {other}")}),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
