//! mcp-remote.ts ported: streamable HTTP (POST per message, JSON or SSE reply, Mcp-Session-Id
//! echo) and legacy HTTP+SSE (GET stream whose first `endpoint` event names the POST target),
//! with the spec's auto fallback on a 4xx initialize.
use serde_json::{json, Value};
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// `${VAR}` in a header value reads the environment, so tokens stay out of config files.
pub fn expand_headers(headers: &Value) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    if let Some(m) = headers.as_object() {
        let re = regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap();
        for (k, v) in m {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let mut err = None;
            let replaced = re.replace_all(&s, |c: &regex::Captures| {
                let name = &c[1];
                match crate::env_file::env_value(name) {
                    Some(val) => val,
                    None => {
                        err = Some(format!("header {k}: environment variable {name} is not set (export it, add it to ~/.tango/env, or put it in the project's .env)"));
                        String::new()
                    }
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            out.push((k.clone(), replaced.into_owned()));
        }
    }
    Ok(out)
}

/// Each SSE event's (event, data) from a body string.
pub fn sse_events(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut event = "message".to_string();
    let mut data: Vec<String> = Vec::new();
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                out.push((event.clone(), data.join("\n")));
            }
            event = "message".to_string();
            data.clear();
        } else if let Some(e) = line.strip_prefix("event:") {
            event = e.trim().to_string();
        } else if let Some(d) = line.strip_prefix("data:") {
            data.push(d.strip_prefix(' ').unwrap_or(d).to_string());
        }
    }
    if !data.is_empty() {
        out.push((event, data.join("\n")));
    }
    out
}

pub struct RemoteTransport {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub kind: Mutex<&'static str>,
    session_id: Mutex<Option<String>>,
    post_url: Mutex<Option<String>>,
    closed: AtomicBool,
    inbox: Mutex<Vec<Value>>,
    agent: ureq::Agent,
}

fn agent(url: &str) -> ureq::Agent {
    crate::net::agent_for(
        url,
        std::time::Duration::from_secs(15),
        std::time::Duration::from_secs(30),
    )
    .build()
}

impl RemoteTransport {
    pub fn new(url: &str, headers: Vec<(String, String)>, kind: &str) -> Arc<RemoteTransport> {
        Arc::new(RemoteTransport {
            url: url.to_string(),
            headers,
            kind: Mutex::new(if kind == "sse" { "sse" } else { "http" }),
            session_id: Mutex::new(None),
            post_url: Mutex::new(None),
            closed: AtomicBool::new(false),
            inbox: Mutex::new(Vec::new()),
            agent: agent(url),
        })
    }

    pub fn alive(&self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }

    fn deliver(&self, data: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let mut inbox = self.inbox.lock().unwrap();
        match msg {
            Value::Array(a) => inbox.extend(a),
            other => inbox.push(other),
        }
    }

    pub fn take_messages(&self) -> Vec<Value> {
        std::mem::take(&mut *self.inbox.lock().unwrap())
    }

    /// For SSE: open the stream and wait for the endpoint event. HTTP needs no setup.
    pub fn open(self: &Arc<Self>) -> Result<(), String> {
        if *self.kind.lock().unwrap() == "sse" {
            self.open_sse()?;
        }
        Ok(())
    }

    pub fn fall_back_to_sse(self: &Arc<Self>) -> Result<(), String> {
        *self.kind.lock().unwrap() = "sse";
        *self.session_id.lock().unwrap() = None;
        self.open_sse()
    }

    fn open_sse(self: &Arc<Self>) -> Result<(), String> {
        let mut req = self.agent.get(&self.url).set("accept", "text/event-stream");
        for (k, v) in &self.headers {
            req = req.set(k, v);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(format!("GET {}: HTTP {code}", self.url))
            }
            Err(e) => return Err(format!("GET {}: {e}", self.url)),
        };
        let reader = resp.into_reader();
        let mut lines = std::io::BufReader::new(reader).lines();
        // first event must be `endpoint`
        let mut event = "message".to_string();
        let mut data: Vec<String> = Vec::new();
        let mut endpoint: Option<String> = None;
        while let Some(Ok(line)) = lines.next() {
            let line = line.strip_suffix('\r').unwrap_or(&line).to_string();
            if line.is_empty() {
                if !data.is_empty() {
                    if event == "endpoint" {
                        endpoint = Some(data.join("\n"));
                        break;
                    }
                    event = "message".to_string();
                    data.clear();
                }
            } else if let Some(e) = line.strip_prefix("event:") {
                event = e.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data:") {
                data.push(d.strip_prefix(' ').unwrap_or(d).to_string());
            }
        }
        let ep = endpoint.ok_or_else(|| {
            format!(
                "{}: the SSE stream did not start with an endpoint event",
                self.url
            )
        })?;
        let base = url::Url::parse(&self.url).map_err(|e| e.to_string())?;
        let post = base.join(ep.trim()).map_err(|e| e.to_string())?.to_string();
        *self.post_url.lock().unwrap() = Some(post);
        let me = self.clone();
        std::thread::spawn(move || {
            let mut event = "message".to_string();
            let mut data: Vec<String> = Vec::new();
            for line in lines.flatten() {
                let line = line.strip_suffix('\r').unwrap_or(&line).to_string();
                if line.is_empty() {
                    if !data.is_empty() {
                        if event == "message" {
                            me.deliver(&data.join("\n"));
                        }
                        event = "message".to_string();
                        data.clear();
                    }
                } else if let Some(e) = line.strip_prefix("event:") {
                    event = e.trim().to_string();
                } else if let Some(d) = line.strip_prefix("data:") {
                    data.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                }
            }
            if !data.is_empty() && event == "message" {
                me.deliver(&data.join("\n"));
            }
            if me.alive() {
                me.closed.store(true, Ordering::SeqCst);
            }
        });
        Ok(())
    }

    /// POST one message; the reply (JSON or SSE) is delivered to the inbox.
    pub fn send(&self, msg: &Value) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("connection closed".into());
        }
        let kind = *self.kind.lock().unwrap();
        let target = if kind == "sse" {
            self.post_url
                .lock()
                .unwrap()
                .clone()
                .ok_or("connection closed")?
        } else {
            self.url.clone()
        };
        let mut req = self
            .agent
            .post(&target)
            .set("content-type", "application/json")
            .set("accept", "application/json, text/event-stream")
            .set("connection", "close");
        for (k, v) in &self.headers {
            req = req.set(k, v);
        }
        if let Some(sid) = self.session_id.lock().unwrap().clone() {
            req = req.set("mcp-session-id", &sid);
        }
        let resp = match req.send_string(&serde_json::to_string(msg).unwrap()) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                let b: String = body.chars().take(300).collect();
                return Err(format!(
                    "POST {target}: HTTP {code}{}",
                    if b.is_empty() {
                        String::new()
                    } else {
                        format!(" {b}")
                    }
                ));
            }
            Err(e) => return Err(format!("POST {target}: {e}")),
        };
        if let Some(sid) = resp.header("mcp-session-id") {
            *self.session_id.lock().unwrap() = Some(sid.to_string());
        }
        let status = resp.status();
        let type_ = resp.header("content-type").unwrap_or("").to_string();
        if kind == "sse" || status == 202 {
            let mut sink = Vec::new();
            let _ = resp.into_reader().read_to_end(&mut sink);
            return Ok(());
        }
        let body = resp.into_string().map_err(|e| e.to_string())?;
        if type_.contains("text/event-stream") {
            for (ev, data) in sse_events(&body) {
                if ev == "message" {
                    self.deliver(&data);
                }
            }
        } else if !body.trim().is_empty() {
            self.deliver(&body);
        }
        Ok(())
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().unwrap().clone()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if *self.kind.lock().unwrap() == "http" {
            if let Some(sid) = self.session_id.lock().unwrap().clone() {
                let mut req = self.agent.delete(&self.url).set("mcp-session-id", &sid);
                for (k, v) in &self.headers {
                    req = req.set(k, v);
                }
                let _ = req.call();
            }
        }
    }
}

static REMOTES: Mutex<Option<std::collections::HashMap<String, Arc<RemoteTransport>>>> =
    Mutex::new(None);

pub fn remote(
    name: &str,
    url: &str,
    headers: Vec<(String, String)>,
    kind: &str,
) -> Arc<RemoteTransport> {
    let mut g = REMOTES.lock().unwrap();
    let map = g.get_or_insert_with(Default::default);
    map.entry(name.to_string())
        .or_insert_with(|| RemoteTransport::new(url, headers, kind))
        .clone()
}

pub fn status_json(t: &RemoteTransport) -> Value {
    json!({"kind": *t.kind.lock().unwrap(), "alive": t.alive(), "sessionId": t.session_id(), "messages": t.take_messages()})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sse_framing() {
        let body =
            "event: endpoint\ndata: /msg\n\nevent: message\ndata: {\"a\":1}\ndata: {\"b\":2}\n\n";
        assert_eq!(
            sse_events(body),
            vec![
                ("endpoint".into(), "/msg".into()),
                ("message".into(), "{\"a\":1}\n{\"b\":2}".into())
            ]
        );
    }
    #[test]
    fn headers_expand() {
        std::env::set_var("TANGO_MCP_TEST_TOKEN", "tok123");
        let h = json!({"authorization": "Bearer ${TANGO_MCP_TEST_TOKEN}"});
        assert_eq!(
            expand_headers(&h).unwrap(),
            vec![("authorization".into(), "Bearer tok123".into())]
        );
        let bad = json!({"x": "${TANGO_MCP_MISSING_VAR}"});
        assert!(expand_headers(&bad)
            .unwrap_err()
            .contains("TANGO_MCP_MISSING_VAR"));
        std::env::remove_var("TANGO_MCP_TEST_TOKEN");
    }
}

/// One parity scenario: open → send initialize → (auto: fallback on 4xx) → send a call → status.
pub fn scenario(
    name: &str,
    url: &str,
    headers: Vec<(String, String)>,
    kind: &str,
    scene: &str,
) -> Value {
    let t = remote(name, url, headers, kind);
    let mut steps: Vec<Value> = Vec::new();
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
    let open_err = t.open().err();
    if let Some(e) = &open_err {
        steps.push(json!({"open": e}));
    }
    if open_err.is_none() {
        match t.send(&init) {
            Ok(()) => steps.push(json!({"send": "ok"})),
            Err(e) => {
                steps.push(json!({"send": e.clone()}));
                let is4xx = e.contains("HTTP 4");
                if scene == "auto" && is4xx {
                    match t.fall_back_to_sse() {
                        Ok(()) => {
                            steps.push(json!({"fallback": "ok"}));
                            match t.send(&init) {
                                Ok(()) => steps.push(json!({"send": "ok"})),
                                Err(e2) => steps.push(json!({"send": e2})),
                            }
                        }
                        Err(e2) => steps.push(json!({"fallback": e2})),
                    }
                }
            }
        }
        if t.alive() {
            match t.send(&call) {
                Ok(()) => steps.push(json!({"send": "ok"})),
                Err(e) => steps.push(json!({"send": e})),
            }
        }
    }
    // give the SSE reader thread a moment to deliver
    std::thread::sleep(std::time::Duration::from_millis(300));
    let st = status_json(&t);
    t.close();
    json!({"steps": steps, "status": st})
}
