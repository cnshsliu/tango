//! JSON-line driver for permission parity: parse / suggest / decide over a corpus.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::permissions::{self, AllowRule, Decision};

fn rule_json(r: &AllowRule) -> Value {
    match r {
        AllowRule::Tool(v) => json!({"kind":"tool","value":v}),
        AllowRule::Path(v) => json!({"kind":"path","value":v}),
        AllowRule::Bash(v) => json!({"kind":"bash","value":v}),
    }
}
fn dec_json(d: Decision) -> Value {
    match d {
        Decision::Allow => json!({"action":"allow"}),
        Decision::Ask(r) => json!({"action":"ask","reason":r}),
        Decision::Deny(r) => json!({"action":"deny","reason":r}),
    }
}
fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let v = match req["op"].as_str().unwrap_or("") {
            "parse" => match permissions::parse_rule(req["rule"].as_str().unwrap_or("")) {
                Ok(r) => json!({"ok":true,"rule":rule_json(&r)}),
                Err(e) => json!({"ok":false,"error":e}),
            },
            "suggest" => json!({"rules": permissions::suggest_rules(&req["call"])}),
            "decide" => {
                let rules: Vec<AllowRule> = req["rules"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| {
                                Some(match r["kind"].as_str()? {
                                    "tool" => AllowRule::Tool(r["value"].as_str()?.into()),
                                    "path" => AllowRule::Path(r["value"].as_str()?.into()),
                                    _ => AllowRule::Bash(r["value"].as_str()?.into()),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let extra: Vec<String> = req["extraDirs"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                dec_json(permissions::decide(
                    req["mode"].as_str().unwrap_or("ask"),
                    &req["call"],
                    req["cwd"].as_str().unwrap_or("/w"),
                    &rules,
                    &extra,
                ))
            }
            other => json!({"error": format!("bad op {other}")}),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
