//! MCP stdio client ported from src/core/mcp.ts: initialize → tools/list → tools/call over
//! JSONL, bridged names mcp_<server>_<tool>, timeouts that never kill a live server, and a
//! capped lazy reconnect. Remote (http/sse) transport lands with mcp-remote.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bridged tool name: mcp_<server>_<tool>; appends _2/_3… when the name is already taken.
pub fn bridge_name(server: &str, tool: &str, taken: &mut Vec<String>) -> String {
    let base: String = format!("mcp_{server}_{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    taken.push(name.clone());
    name
}

struct State {
    pending: HashMap<u64, std::sync::mpsc::Sender<Result<Value, String>>>,
    seq: u64,
    connected: bool,
    exited: bool,
}

pub struct McpServer {
    pub name: String,
    pub spec: Value,
    pub last_error: Mutex<Option<String>>,
    state: Arc<Mutex<State>>,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    reconnects: Mutex<u32>,
    last_reconnect_at: Mutex<Instant>,
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

impl McpServer {
    pub fn new(name: &str, spec: Value) -> Arc<McpServer> {
        Arc::new(McpServer {
            name: name.to_string(),
            spec,
            last_error: Mutex::new(None),
            state: Arc::new(Mutex::new(State {
                pending: HashMap::new(),
                seq: 0,
                connected: false,
                exited: false,
            })),
            stdin: Mutex::new(None),
            child: Mutex::new(None),
            reconnects: Mutex::new(0),
            last_reconnect_at: Mutex::new(Instant::now() - Duration::from_secs(120)),
        })
    }

    pub fn target(&self) -> String {
        if let Some(u) = self.spec["url"].as_str() {
            return u.to_string();
        }
        let mut parts = vec![self.spec["command"].as_str().unwrap_or("").to_string()];
        if let Some(a) = self.spec["args"].as_array() {
            for v in a {
                parts.push(v.as_str().unwrap_or("").to_string());
            }
        }
        parts.join(" ")
    }

    pub fn connected(&self) -> bool {
        self.state.lock().unwrap().connected
    }

    fn alive(&self) -> bool {
        let mut c = self.child.lock().unwrap();
        match c.as_mut() {
            Some(ch) => matches!(ch.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn reject_all(&self, why: &str) {
        let mut s = self.state.lock().unwrap();
        s.connected = false;
        for (_, tx) in s.pending.drain() {
            let _ = tx.send(Err(why.to_string()));
        }
    }

    /// Spawn + handshake; a failure leaves a disconnected server with last_error.
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        self.stop();
        if self.spec["url"].as_str().is_some() {
            return Err("remote transport not available in this build".into());
        }
        let cmd = self.spec["command"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("needs command (stdio) or url (remote)")?;
        let args: Vec<String> = self.spec["args"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let mut c = Command::new(cmd);
        c.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let extra: std::collections::BTreeMap<String, String> = self.spec["env"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        for (k, v) in crate::env_file::child_env(&extra) {
            c.env(k, v);
        }
        // An MCP server is a user-configured program and speaks JSON-RPC over pipes: keep it off
        // the terminal, so a server that does job control cannot stop the session.
        crate::shell::detach_from_terminal(&mut c);
        let mut child = c
            .spawn()
            .map_err(|e| format!("mcp server \"{}\" failed to start: {e}", self.name))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        *self.stdin.lock().unwrap() = stdin;
        *self.child.lock().unwrap() = Some(child);
        {
            let st = self.state.clone();
            let name = self.name.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let t = line.trim();
                    if t.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(t) else {
                        continue;
                    };
                    let id = match msg.get("id").and_then(Value::as_u64) {
                        Some(i) => i,
                        None => continue,
                    };
                    let tx = st.lock().unwrap().pending.remove(&id);
                    if let Some(tx) = tx {
                        let res = if let Some(err) = msg.get("error") {
                            Err(format!(
                                "mcp {name}: {}",
                                err["message"].as_str().unwrap_or("")
                            ))
                        } else {
                            Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                        };
                        let _ = tx.send(res);
                    }
                }
                let mut s = st.lock().unwrap();
                s.connected = false;
                s.exited = true;
                for (_, tx) in s.pending.drain() {
                    let _ = tx.send(Err(format!("mcp server \"{name}\" exited")));
                }
            });
        }
        {
            let name = self.name.clone();
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = String::new();
                let mut r = stderr;
                let _ = r.read_to_string(&mut buf);
                let t = buf.trim();
                if !t.is_empty() {
                    eprintln!(
                        "{}",
                        format!("[mcp {name}] {t}")
                            .chars()
                            .take(300)
                            .collect::<String>()
                    );
                }
            });
        }
        self.handshake()
    }

    fn handshake(&self) -> Result<(), String> {
        self.request("initialize", json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "tango", "version": VERSION}}))?;
        self.notify("notifications/initialized", json!({}));
        self.state.lock().unwrap().connected = true;
        Ok(())
    }

    fn write_msg(&self, msg: Value) {
        if let Some(sin) = self.stdin.lock().unwrap().as_mut() {
            let _ = sin.write_all(format!("{}\n", serde_json::to_string(&msg).unwrap()).as_bytes());
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.write_msg(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    pub fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let (id, rx) = {
            let mut s = self.state.lock().unwrap();
            if !self.alive() {
                return Err(format!("mcp server \"{}\" is not running", self.name));
            }
            s.seq += 1;
            let id = s.seq;
            let (tx, rx) = std::sync::mpsc::channel();
            s.pending.insert(id, tx);
            (id, rx)
        };
        self.write_msg(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(r) => r,
            Err(_) => {
                self.state.lock().unwrap().pending.remove(&id);
                Err(format!("mcp {}: {method} timed out", self.name))
            }
        }
    }

    pub fn list_tools(&self) -> Result<Vec<Value>, String> {
        let r = self.request("tools/list", json!({}))?;
        Ok(r["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|t| {
                        json!({
                            "server": self.name,
                            "name": t["name"],
                            "description": t["description"].as_str().unwrap_or(""),
                            "inputSchema": if t["inputSchema"].is_null() { json!({"type":"object","properties":{}}) } else { t["inputSchema"].clone() }
                        })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// tools/call with the capped lazy reconnect (3 attempts, then a minute cooldown).
    pub fn call_tool(self: &Arc<Self>, name: &str, args: Value) -> Value {
        if !self.connected() || !self.alive() {
            let budget_ok = {
                let n = *self.reconnects.lock().unwrap();
                n < 3 || self.last_reconnect_at.lock().unwrap().elapsed() > Duration::from_secs(60)
            };
            if budget_ok {
                *self.reconnects.lock().unwrap() += 1;
                *self.last_reconnect_at.lock().unwrap() = Instant::now();
                match self.start() {
                    Ok(()) => *self.reconnects.lock().unwrap() = 0,
                    Err(e) => {
                        *self.last_error.lock().unwrap() = Some(e.clone());
                        return json!({"text": format!("mcp {}: reconnect failed ({e})", self.name), "isError": true});
                    }
                }
            } else {
                return json!({"text": format!("mcp {}: reconnect budget exhausted (3 attempts; retries again in a minute)", self.name), "isError": true});
            }
        }
        let r = match self.request("tools/call", json!({"name": name, "arguments": args})) {
            Ok(v) => v,
            Err(e) => return json!({"text": e, "isError": true}),
        };
        let text = r["content"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        if c["type"].as_str() == Some("text") {
                            c["text"].as_str().unwrap_or("").to_string()
                        } else {
                            format!("[{}]", c["type"].as_str().unwrap_or(""))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        json!({"text": text, "isError": r["isError"].as_bool() == Some(true)})
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().connected = false;
        if let Some(ch) = self.child.lock().unwrap().as_mut() {
            let _ = ch.kill();
        }
        *self.child.lock().unwrap() = None;
        *self.stdin.lock().unwrap() = None;
    }
}

static SERVERS: Mutex<Option<HashMap<String, Arc<McpServer>>>> = Mutex::new(None);

pub fn server(name: &str, spec: Value) -> Arc<McpServer> {
    let mut g = SERVERS.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    map.entry(name.to_string())
        .or_insert_with(|| McpServer::new(name, spec))
        .clone()
}

/// Spawn+handshake every configured server; failures degrade to a disconnected entry.
pub fn connect_servers(servers: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(m) = servers.as_object() {
        for (name, spec) in m {
            if spec["enabled"].as_bool() == Some(false) {
                continue;
            }
            let s = server(name, spec.clone());
            let err = s.start().err();
            if let Some(e) = &err {
                *s.last_error.lock().unwrap() = Some(e.clone());
                eprintln!("[mcp {name}] connect failed: {e}");
            }
            out.push(json!({"name": name, "connected": s.connected(), "target": s.target(), "lastError": s.last_error.lock().unwrap().clone()}));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_names_collide_deterministically() {
        let mut taken = vec!["mcp_s_t".to_string()];
        assert_eq!(bridge_name("s", "t", &mut taken), "mcp_s_t_2");
        assert_eq!(bridge_name("s", "t", &mut taken), "mcp_s_t_3");
        assert_eq!(bridge_name("a b", "c.d", &mut taken), "mcp_a_b_c_d");
    }
}
