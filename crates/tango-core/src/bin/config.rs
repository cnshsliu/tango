//! Stateless JSON-line driver over the Rust config/model layer for cross-implementation parity.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::config;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let v = match req["op"].as_str().unwrap_or("") {
            "load" => config::load_config(),
            "save" => match config::save_config(&req["cfg"]) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => json!({ "error": e.to_string() }),
            },
            "models" => json!({ "models": config::load_models() }),
            "pick" => match config::pick_model(
                &config::load_models(),
                &config::load_config(),
                req["wanted"].as_str(),
            ) {
                Ok(m) => json!({ "id": m["id"] }),
                Err(e) => json!({ "error": e }),
            },
            other => json!({ "error": format!("bad op {other}") }),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
