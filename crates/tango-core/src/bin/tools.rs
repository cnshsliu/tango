//! JSON-line driver for tool parity (parity/leaf-tools.mjs).
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::tools;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let cwd = req["cwd"].as_str().unwrap_or(".");
        let i = &req["input"];
        let s = |k: &str| i[k].as_str().unwrap_or("").to_string();
        let v = match req["tool"].as_str().unwrap_or("") {
            "read" => tools::read_tool(cwd, &s("path"), i["offset"].as_u64().unwrap_or(1) as usize, i["limit"].as_u64().unwrap_or(2000) as usize),
            "write" => tools::write_tool(cwd, &s("path"), &s("content")),
            "edit" => tools::edit_tool(cwd, &s("path"), &s("old"), &s("new")),
            "grep" => tools::grep_tool(cwd, &s("pattern"), i["path"].as_str().unwrap_or("."), i["glob"].as_str(), i["ignoreCase"].as_bool().unwrap_or(false), i["limit"].as_u64().unwrap_or(200) as usize),
            "find" => tools::find_tool(cwd, &s("pattern"), i["path"].as_str().unwrap_or("."), i["limit"].as_u64().unwrap_or(500) as usize),
            "ls" => tools::ls_tool(cwd, i["path"].as_str().unwrap_or(".")),
            "bash" => tools::bash_tool(cwd, &s("command"), i["timeout"].as_f64().unwrap_or(120.0)),
            other => json!({"error": format!("bad tool {other}")}),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
