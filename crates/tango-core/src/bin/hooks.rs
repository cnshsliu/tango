//! JSON-line driver for hook-runner parity (parity/leaf-hooks.mjs).
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::hooks;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let cfg = hooks::merge_hook_configs(&[req["cfg"].clone()]);
        let o = hooks::run_hooks(
            &cfg,
            req["event"].as_str().unwrap_or("Stop"),
            &req["payload"],
            req["cwd"].as_str().unwrap_or("."),
            req["tool"].as_str(),
            req["projectDir"].as_str(),
        );
        let mut v = json!({});
        if let Some(b) = o.block {
            v["block"] = json!(b);
        }
        if !o.context.is_empty() {
            v["context"] = json!(o.context);
        }
        if let Some(s) = o.stop {
            v["stop"] = json!(s);
        }
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
