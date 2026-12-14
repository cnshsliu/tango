//! LSP client ported from src/core/lsp.ts + npm-bin.ts: JSON-RPC 2.0 over stdio with
//! Content-Length framing, one server per (language, root), server→client requests answered
//! empty, publishDiagnostics kept per file. Reader/stderr run on threads; requests wait on a
//! channel with the same timeouts as the TS promises.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct ServerDef {
    pub language: &'static str,
    pub exts: &'static [&'static str],
    pub markers: &'static [&'static str],
    pub commands: &'static [(&'static str, &'static [&'static str])],
    pub install: &'static [(&'static str, &'static str)],
}

pub const SERVERS: &[ServerDef] = &[
    ServerDef {
        language: "typescript",
        exts: &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
        markers: &["tsconfig.json", "jsconfig.json", "package.json"],
        commands: &[
            ("node_modules/.bin/typescript-language-server", &["--stdio"]),
            ("typescript-language-server", &["--stdio"]),
        ],
        install: &[(
            "npm",
            "npm install -g typescript-language-server typescript",
        )],
    },
    ServerDef {
        language: "python",
        exts: &[".py"],
        markers: &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
        ],
        commands: &[
            (".venv/bin/pyright-langserver", &["--stdio"]),
            ("node_modules/.bin/pyright-langserver", &["--stdio"]),
            ("pyright-langserver", &["--stdio"]),
        ],
        install: &[
            ("npm", "npm install -g pyright"),
            ("pipx", "pipx install pyright"),
            ("brew", "brew install pyright"),
        ],
    },
    ServerDef {
        language: "rust",
        exts: &[".rs"],
        markers: &["Cargo.toml"],
        commands: &[("rust-analyzer", &[])],
        install: &[
            ("rustup", "rustup component add rust-analyzer"),
            ("brew", "brew install rust-analyzer"),
        ],
    },
    ServerDef {
        language: "go",
        exts: &[".go"],
        markers: &["go.mod"],
        commands: &[("gopls", &[])],
        install: &[
            ("go", "go install golang.org/x/tools/gopls@latest"),
            ("brew", "brew install gopls"),
        ],
    },
    ServerDef {
        language: "c",
        exts: &[".c", ".h", ".cc", ".cpp", ".hpp", ".m"],
        markers: &["compile_commands.json", "CMakeLists.txt", "Makefile"],
        commands: &[("clangd", &[])],
        install: &[
            ("brew", "brew install llvm"),
            ("apt-get", "sudo apt-get install -y clangd"),
        ],
    },
];

fn extname(file: &str) -> String {
    std::path::Path::new(file)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

pub fn server_for(file: &str) -> Option<&'static ServerDef> {
    let e = extname(file);
    SERVERS.iter().find(|s| s.exts.contains(&e.as_str()))
}

fn dirname(p: &str) -> String {
    match std::path::Path::new(p).parent() {
        Some(x) if x.as_os_str().is_empty() => ".".to_string(),
        Some(x) => x.to_string_lossy().into_owned(),
        None => "/".to_string(),
    }
}

/// Nearest ancestor directory holding a marker; else the file's directory.
pub fn find_root(file: &str, markers: &[&str], stop: Option<&str>) -> String {
    let mut dir = dirname(file);
    loop {
        if markers
            .iter()
            .any(|m| std::path::Path::new(&dir).join(m).exists())
        {
            return dir;
        }
        let parent = dirname(&dir);
        if parent == dir || Some(dir.as_str()) == stop {
            return dirname(file);
        }
        dir = parent;
    }
}

pub fn search_dirs() -> Vec<String> {
    let home = dirs_home();
    let mut extra = vec![
        format!("{home}/.cargo/bin"),
        format!(
            "{}/bin",
            std::env::var("GOPATH").unwrap_or_else(|_| format!("{home}/go"))
        ),
        format!("{home}/.local/bin"),
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
    ];
    if let Ok(appdata) = std::env::var("APPDATA") {
        extra.push(format!("{appdata}/npm"));
    }
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut dirs: Vec<String> = std::env::var("PATH")
        .unwrap_or_default()
        .split(sep)
        .map(|s| s.to_string())
        .chain(extra)
        .filter(|s| !s.is_empty())
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

fn dirs_home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_default())
}

pub fn on_path(name: &str) -> Option<String> {
    let suffixes: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for p in search_dirs() {
        for suffix in suffixes {
            let full = std::path::Path::new(&p).join(format!("{name}{suffix}"));
            if full.exists() {
                return Some(full.to_string_lossy().into_owned());
            }
        }
    }
    None
}

pub fn install_command(def: &ServerDef) -> Option<&'static str> {
    def.install
        .iter()
        .find(|(needs, _)| on_path(needs).is_some())
        .map(|(_, cmd)| *cmd)
}

static RUNS: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

/// Does the binary actually run? Probed once per path (rustup proxies exit non-zero).
pub fn usable(path: &str) -> bool {
    let mut guard = RUNS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(ok) = map.get(path) {
        return *ok;
    }
    let ok = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    map.insert(path.to_string(), ok);
    ok
}

pub fn forget_probes() {
    if let Some(m) = RUNS.lock().unwrap().as_mut() {
        m.clear();
    }
}

/// npm-bin.ts: the shim on POSIX, `node <entry>` on Windows.
pub fn npm_bin_command(root: &str, name: &str, extra: &[&str]) -> Option<(String, Vec<String>)> {
    if !cfg!(windows) {
        let shim = std::path::Path::new(root)
            .join("node_modules/.bin")
            .join(name);
        return if shim.exists() {
            Some((
                shim.to_string_lossy().into_owned(),
                extra.iter().map(|s| s.to_string()).collect(),
            ))
        } else {
            None
        };
    }
    let entry = bin_entry(
        &std::path::Path::new(root)
            .join("node_modules")
            .to_string_lossy(),
        name,
    )
    .or_else(|| {
        std::env::var("APPDATA")
            .ok()
            .and_then(|a| bin_entry(&format!("{a}/npm/node_modules"), name))
    });
    // the native binary is not node: the entry script runs under the node on PATH
    entry.map(|e| {
        (
            "node".to_string(),
            std::iter::once(e)
                .chain(extra.iter().map(|s| s.to_string()))
                .collect(),
        )
    })
}

fn bin_entry(mods: &str, name: &str) -> Option<String> {
    let mut candidates = vec![std::path::Path::new(mods).join(name)];
    if let Ok(rd) = std::fs::read_dir(mods) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if !(ft.is_dir() || ft.is_symlink()) || n.starts_with('.') {
                continue;
            }
            if n.starts_with('@') {
                if let Ok(sub) = std::fs::read_dir(e.path()) {
                    for s in sub.flatten() {
                        candidates.push(s.path());
                    }
                }
            } else {
                candidates.push(e.path());
            }
        }
    }
    for dir in candidates {
        // a candidate that is not this package (no package.json, no bin, another name) is
        // skipped: the next one may be it. Returning here ended the search at the first
        // neighbor in node_modules, which is nearly always some other package.
        let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else {
            continue;
        };
        let Ok(pkg) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(bin) = pkg.get("bin") else {
            continue;
        };
        let rel = match bin {
            Value::String(s) => {
                let pn = pkg.get("name").and_then(Value::as_str).unwrap_or("");
                if pn == name || pn.ends_with(&format!("/{name}")) {
                    Some(s.clone())
                } else {
                    None
                }
            }
            Value::Object(_) => bin.get(name).and_then(Value::as_str).map(|s| s.to_string()),
            _ => None,
        };
        let Some(rel) = rel else { continue };
        let entry = dir.join(rel);
        if entry.exists() {
            return Some(entry.to_string_lossy().into_owned());
        }
    }
    None
}

/// The first command that exists: a relative path under the root, or a name on PATH.
pub fn resolve_command(def: &ServerDef, root: &str) -> Option<(String, Vec<String>)> {
    for (cmd, args) in def.commands {
        if cmd.contains('/') {
            let mut dir = root.to_string();
            loop {
                let base = cmd.rsplit('/').next().unwrap_or(cmd);
                if let Some(found) = npm_bin_command(&dir, base, args) {
                    return Some(found);
                }
                let parent = dirname(&dir);
                if parent == dir {
                    break;
                }
                dir = parent;
            }
        } else {
            if cfg!(windows) {
                if let Ok(appdata) = std::env::var("APPDATA") {
                    if let Some(g) = npm_bin_command(&format!("{appdata}/npm"), cmd, args) {
                        return Some(g);
                    }
                }
            }
            if let Some(found) = on_path(cmd) {
                if usable(&found) {
                    return Some((found, args.iter().map(|s| s.to_string()).collect()));
                }
            }
        }
    }
    None
}

struct State {
    lang: &'static str,
    pending: HashMap<u64, std::sync::mpsc::Sender<Result<Value, String>>>,
    opened: HashMap<String, u64>,
    published: HashMap<String, Value>,
    exited: bool,
    stderr: String,
    seq: u64,
}

pub struct LspClient {
    pub language: &'static str,
    pub root: String,
    pub started_at: Instant,
    state: Arc<Mutex<State>>,
    stdin: Mutex<ChildStdin>,
    child: Arc<Mutex<Child>>,
}

fn frame(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_string(msg).unwrap();
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
}

impl LspClient {
    pub fn new(
        def: &'static ServerDef,
        root: &str,
        cmd: &(String, Vec<String>),
    ) -> Result<Arc<LspClient>, String> {
        let mut child = Command::new(&cmd.0);
        child
            .args(&cmd.1)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A language server is a user-configured program and talks over pipes: keep it off the
        // terminal, so a server that does job control cannot stop the session.
        crate::shell::detach_from_terminal(&mut child);
        let mut child = child
            .spawn()
            .map_err(|e| format!("{} language server: {e}", def.language))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let state = Arc::new(Mutex::new(State {
            lang: def.language,
            pending: HashMap::new(),
            opened: HashMap::new(),
            published: HashMap::new(),
            exited: false,
            stderr: String::new(),
            seq: 0,
        }));
        let child = Arc::new(Mutex::new(child));
        let client = Arc::new(LspClient {
            language: def.language,
            root: root.to_string(),
            started_at: Instant::now(),
            state: state.clone(),
            stdin: Mutex::new(stdin),
            child: child.clone(),
        });
        // stderr tail (kept for error messages)
        {
            let st = state.clone();
            std::thread::spawn(move || {
                let mut buf = String::new();
                let mut r = stderr;
                let _ = r.read_to_string(&mut buf);
                let mut s = st.lock().unwrap();
                s.stderr = tail(&buf, 4000);
            });
        }
        // exit watcher: fail pending with the exit code like the TS 'exit' event
        {
            let st = state.clone();
            let ch = child.clone();
            std::thread::spawn(move || {
                let status = loop {
                    match ch.lock().unwrap().try_wait() {
                        Ok(Some(st)) => break st,
                        Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                        Err(_) => break std::process::ExitStatus::default(),
                    }
                };
                let mut s = st.lock().unwrap();
                s.exited = true;
                let err = format!(
                    "{} language server exited ({}): {}",
                    s.lang,
                    status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "null".into()),
                    tail(&s.stderr, 500)
                );
                for (_, tx) in s.pending.drain() {
                    let _ = tx.send(Err(err.clone()));
                }
            });
        }
        // stdout framing
        {
            let st = state.clone();
            let weak = Arc::downgrade(&client);
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    loop {
                        let sep = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            Some(s) => s,
                            None => break,
                        };
                        let header = String::from_utf8_lossy(&buf[..sep]).into_owned();
                        let len = regex::Regex::new(r"(?i)Content-Length:\s*(\d+)")
                            .unwrap()
                            .captures(&header)
                            .and_then(|c| c[1].parse::<usize>().ok());
                        let len = match len {
                            Some(l) => l,
                            None => {
                                buf.drain(..sep + 4);
                                continue;
                            }
                        };
                        if buf.len() < sep + 4 + len {
                            break;
                        }
                        let body =
                            String::from_utf8_lossy(&buf[sep + 4..sep + 4 + len]).into_owned();
                        buf.drain(..sep + 4 + len);
                        let msg: Value = match serde_json::from_str(&body) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        let reply = on_message(&st, &msg);
                        if let Some(reply) = reply {
                            if let Some(c) = weak.upgrade() {
                                let _ = c.stdin.lock().unwrap().write_all(&frame(&reply));
                            }
                        }
                    }
                }
                let mut s = st.lock().unwrap();
                s.exited = true;
                let err = format!(
                    "{} language server exited (null): {}",
                    s.lang,
                    tail(&s.stderr, 500)
                );
                for (_, tx) in s.pending.drain() {
                    let _ = tx.send(Err(err.clone()));
                }
            });
        }
        client.initialize()?;
        Ok(client)
    }

    fn write(&self, msg: Value) {
        let mut full = json!({"jsonrpc": "2.0"});
        if let (Some(a), Some(b)) = (full.as_object_mut(), msg.as_object()) {
            for (k, v) in b {
                a.insert(k.clone(), v.clone());
            }
        }
        let _ = self.stdin.lock().unwrap().write_all(&frame(&full));
    }

    fn raw(&self, method: &str, params: Value, timeout_ms: u64) -> Result<Value, String> {
        let (id, rx) = {
            let mut s = self.state.lock().unwrap();
            if s.exited {
                return Err(format!(
                    "{} language server is not running: {}",
                    self.language,
                    tail(&s.stderr, 300)
                ));
            }
            s.seq += 1;
            let id = s.seq;
            let (tx, rx) = std::sync::mpsc::channel();
            s.pending.insert(id, tx);
            (id, rx)
        };
        self.write(json!({"id": id, "method": method, "params": params}));
        match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(r) => r,
            Err(_) => {
                self.state.lock().unwrap().pending.remove(&id);
                Err(format!(
                    "{} language server: {method} timed out after {}s",
                    self.language,
                    timeout_ms / 1000
                ))
            }
        }
    }

    fn initialize(&self) -> Result<(), String> {
        let root_uri = path_to_file_url(&self.root);
        self.raw(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "workspaceFolders": [{"uri": root_uri, "name": self.root.split('/').last().unwrap_or("")}],
                "capabilities": {
                    "textDocument": {
                        "publishDiagnostics": {"relatedInformation": true, "tagSupport": {"valueSet": [1, 2]}, "codeDescriptionSupport": true},
                        "definition": {"linkSupport": true},
                        "references": {},
                        "hover": {"contentFormat": ["markdown", "plaintext"]},
                        "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                        "implementation": {"linkSupport": true},
                        "callHierarchy": {}
                    },
                    "workspace": {"symbol": {}, "workspaceFolders": true, "configuration": true}
                }
            }),
            60_000,
        )?;
        self.write(json!({"method": "initialized", "params": {}}));
        Ok(())
    }

    /// didOpen once per file (didChange when re-opened).
    pub fn open(&self, file: &str) -> Result<String, String> {
        let uri = path_to_file_url(file);
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let mut s = self.state.lock().unwrap();
        let prev = s.opened.get(&uri).copied();
        let version = prev.unwrap_or(0) + 1;
        match prev {
            None => self.write(json!({"method": "textDocument/didOpen", "params": {"textDocument": {"uri": uri, "languageId": self.language, "version": version, "text": text}}})),
            Some(_) => self.write(json!({"method": "textDocument/didChange", "params": {"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]}})),
        }
        s.opened.insert(uri.clone(), version);
        Ok(uri)
    }

    pub fn latest_diagnostics(&self, file: &str) -> Option<Value> {
        self.state.lock().unwrap().published.get(file).cloned()
    }

    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout_ms: Option<u64>,
    ) -> Result<Value, String> {
        self.raw(method, params, timeout_ms.unwrap_or(30_000))
    }

    pub fn exited(&self) -> bool {
        self.state.lock().unwrap().exited
    }

    pub fn stop(&self) {
        {
            let mut s = self.state.lock().unwrap();
            if s.exited {
                return;
            }
            s.exited = true;
            s.seq += 1;
            let id = s.seq;
            self.write(json!({"id": id, "method": "shutdown", "params": null}));
            self.write(json!({"method": "exit", "params": null}));
        }
        let child = self.child.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1000));
            let _ = child.lock().unwrap().kill();
        });
    }
}

fn tail(s: &str, n: usize) -> String {
    s.chars()
        .rev()
        .take(n)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

fn on_message(st: &Arc<Mutex<State>>, msg: &Value) -> Option<Value> {
    let id = msg.get("id");
    let method = msg.get("method").and_then(Value::as_str);
    if id.is_some() && !id.unwrap().is_null() && method.is_some() {
        let result = if method == Some("workspace/configuration") {
            Value::Array(
                msg["params"]["items"]
                    .as_array()
                    .map(|a| a.iter().map(|_| Value::Null).collect())
                    .unwrap_or_default(),
            )
        } else {
            Value::Null
        };
        return Some(json!({"id": id.unwrap(), "result": result}));
    }
    if method == Some("textDocument/publishDiagnostics") {
        if let Some(uri) = msg["params"]["uri"].as_str() {
            if uri.starts_with("file:") {
                if let Some(file) = crate::lspfmt::file_url_to_path(uri) {
                    let diags = msg["params"]["diagnostics"].clone();
                    st.lock()
                        .unwrap()
                        .published
                        .insert(file, if diags.is_null() { json!([]) } else { diags });
                }
            }
        }
        return None;
    }
    let id = match id {
        Some(v) if !v.is_null() => v.as_u64()?,
        _ => return None,
    };
    let tx = st.lock().unwrap().pending.remove(&id)?;
    let res = if let Some(err) = msg.get("error") {
        Err(format!(
            "{} language server: {}",
            st.lock().unwrap().lang,
            err.get("message")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
                .unwrap_or_else(|| err.to_string())
        ))
    } else {
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    };
    let _ = tx.send(res);
    None
}

pub fn path_to_file_url(p: &str) -> String {
    let abs = std::path::Path::new(p);
    let s = abs.to_string_lossy();
    let encoded: String = s
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("file://{encoded}")
}

static CLIENTS: Mutex<Option<HashMap<String, Arc<LspClient>>>> = Mutex::new(None);

/// The running client for this file's language and project, started on first use.
pub fn client_for(file: &str, cwd: &str) -> Result<Arc<LspClient>, String> {
    let def = server_for(file).ok_or_else(|| {
        format!(
            "no language server for {} (supported: {})",
            if extname(file).is_empty() {
                "this file type".to_string()
            } else {
                extname(file)
            },
            SERVERS
                .iter()
                .flat_map(|s| s.exts.iter().copied())
                .collect::<Vec<_>>()
                .join(" ")
        )
    })?;
    let root = find_root(file, def.markers, None);
    let key = format!("{}\0{root}", def.language);
    let mut guard = CLIENTS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(live) = map.get(&key) {
        if !live.exited() {
            return Ok(live.clone());
        }
    }
    let cmd = resolve_command(def, &root).or_else(|| resolve_command(def, cwd));
    let cmd = match cmd {
        Some(c) => c,
        None => {
            let mut names: Vec<String> = Vec::new();
            for (c, _) in def.commands {
                let n = c.rsplit('/').next().unwrap_or(c).to_string();
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            let next = match install_command(def) {
                Some(how) => format!("It can be installed with `{how}`: ask the user, then call lsp with op \"install\" and this path (they approve the command), or use grep meanwhile."),
                None => format!("No installer for it was found here ({}); tell the user what to install, and use grep meanwhile.", def.install.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")),
            };
            return Err(format!(
                "no {} language server found (looked for {} under {root} and on PATH). {next}",
                def.language,
                names.join(", ")
            ));
        }
    };
    let client = LspClient::new(def, &root, &cmd)?;
    map.insert(key, client.clone());
    Ok(client)
}

pub fn stop_all() {
    if let Some(m) = CLIENTS.lock().unwrap().as_mut() {
        for c in m.values() {
            c.stop();
        }
        m.clear();
    }
}

// ---------- the lsp tool execute path (src/core/tools/lsp.ts) ----------

pub const OPS: &[&str] = &[
    "install",
    "definition",
    "references",
    "hover",
    "symbols",
    "workspace_symbols",
    "implementation",
    "incoming_calls",
    "outgoing_calls",
];

fn warm_retry<T, F: Fn() -> T, E: Fn(&T) -> bool>(client: &LspClient, ask: F, empty: E) -> T {
    let mut r = ask();
    let mut i = 0;
    while i < 8 && empty(&r) && client.started_at.elapsed() < Duration::from_millis(20_000) {
        std::thread::sleep(Duration::from_millis(1500));
        r = ask();
        i += 1;
    }
    r
}

pub fn lsp_tool(cwd: &str, input: &Value) -> Value {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    let op = s("op");
    if !OPS.contains(&op) {
        return crate::tools::error(format!("op must be one of: {}", OPS.join(", ")));
    }
    let p = std::path::Path::new(s("path"));
    let file = if p.is_absolute() {
        s("path").to_string()
    } else {
        std::path::Path::new(cwd)
            .join(s("path"))
            .to_string_lossy()
            .into_owned()
    };
    if op == "install" {
        return crate::tools::error("install is not available in this build".into());
    }
    let client = match client_for(&file, cwd) {
        Ok(c) => c,
        Err(e) => return crate::tools::error(e),
    };
    let uri = match client.open(&file) {
        Ok(u) => u,
        Err(e) => return crate::tools::error(e),
    };
    if op == "symbols" {
        let r = client.request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
            None,
        );
        let lines = match r {
            Ok(v) => crate::lspfmt::format_symbols(&v, cwd, 0, false),
            Err(e) => return crate::tools::error(e),
        };
        return crate::tools::text(if lines.is_empty() {
            "no symbols".into()
        } else {
            crate::tools::truncate(&lines.join("\n"), crate::tools::MAX_OUTPUT)
        });
    }
    if op == "workspace_symbols" {
        let q = s("query");
        if q.is_empty() {
            return crate::tools::error("workspace_symbols needs query".into());
        }
        let ask = || match client.request("workspace/symbol", json!({"query": q}), None) {
            Ok(v) => crate::lspfmt::format_symbols(&v, cwd, 0, true),
            Err(_) => vec![],
        };
        let lines = warm_retry(&client, ask, |r: &Vec<String>| r.is_empty());
        return crate::tools::text(if lines.is_empty() {
            format!("no symbol matches \"{q}\"")
        } else {
            crate::tools::truncate(
                &lines
                    .iter()
                    .take(100)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
                crate::tools::MAX_OUTPUT,
            )
        });
    }
    let line = input.get("line").and_then(Value::as_u64).unwrap_or(0);
    if line < 1 {
        return crate::tools::error(format!("{op} needs line (1-based)"));
    }
    let src = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) => return crate::tools::error(crate::tools::node_err(&e, "open", &file)),
    };
    let lines: Vec<&str> = src.split('\n').collect();
    let line_text = match lines.get((line - 1) as usize) {
        Some(l) => *l,
        None => {
            return crate::tools::error(format!(
                "line {line} is past the end of {} ({} lines)",
                s("path"),
                lines.len()
            ))
        }
    };
    let character = match crate::lspfmt::position_on(
        line_text,
        input.get("symbol").and_then(Value::as_str),
        input.get("column").and_then(Value::as_u64),
    ) {
        Some(c) => c,
        None => {
            return crate::tools::error(format!(
                "\"{}\" is not on line {line}: {}",
                s("symbol"),
                line_text.trim().chars().take(120).collect::<String>()
            ))
        }
    };
    let pos = json!({"textDocument": {"uri": uri}, "position": {"line": line - 1, "character": character}});
    let ask = || answer(&client, op, &pos, cwd);
    let pred = |r: &Value| {
        !r["isError"].as_bool().unwrap_or(false)
            && crate::lspfmt::not_ready(op, r["content"][0]["text"].as_str().unwrap_or(""))
    };
    warm_retry(&client, ask, pred)
}

fn answer(client: &LspClient, op: &str, pos: &Value, cwd: &str) -> Value {
    let none = |what: &str| {
        crate::tools::text(format!(
            "no {what} found (the server may still be indexing; retry, or fall back to grep)"
        ))
    };
    match op {
        "hover" => match client.request("textDocument/hover", pos.clone(), None) {
            Ok(v) => {
                let h = crate::lspfmt::format_hover(&v);
                if h.is_empty() {
                    none("hover info")
                } else {
                    crate::tools::text(crate::tools::truncate(&h, crate::tools::MAX_OUTPUT))
                }
            }
            Err(e) => crate::tools::error(e),
        },
        "definition" | "implementation" | "references" => {
            let method = if op == "references" {
                "textDocument/references".to_string()
            } else {
                format!("textDocument/{op}")
            };
            let params = if op == "references" {
                let mut p = pos.as_object().unwrap().clone();
                p.insert("context".into(), json!({"includeDeclaration": true}));
                Value::Object(p)
            } else {
                pos.clone()
            };
            match client.request(&method, params, None) {
                Ok(v) => {
                    let lines = crate::lspfmt::format_locations(&v, cwd, 100);
                    if lines.is_empty() {
                        none(op)
                    } else {
                        crate::tools::text(lines.join("\n"))
                    }
                }
                Err(e) => crate::tools::error(e),
            }
        }
        _ => {
            let items = match client.request("textDocument/prepareCallHierarchy", pos.clone(), None)
            {
                Ok(v) => v,
                Err(e) => return crate::tools::error(e),
            };
            let arr = items.as_array().cloned().unwrap_or_default();
            if arr.is_empty() {
                return none("call hierarchy item");
            }
            let method = if op == "incoming_calls" {
                "callHierarchy/incomingCalls"
            } else {
                "callHierarchy/outgoingCalls"
            };
            let calls = match client.request(method, json!({"item": arr[0]}), None) {
                Ok(v) => v.as_array().cloned().unwrap_or_default(),
                Err(e) => return crate::tools::error(e),
            };
            let mut lines: Vec<String> = Vec::new();
            for c in calls.iter().take(100) {
                if op == "incoming_calls" {
                    let from = &c["from"];
                    let ranges = from["fromRanges"].as_array().cloned().unwrap_or_default();
                    let sites: Vec<Value> = if ranges.is_empty() {
                        vec![from["selectionRange"].clone()]
                    } else {
                        ranges
                    };
                    let locs = sites
                        .iter()
                        .map(|r| json!({"uri": from["uri"], "range": r}))
                        .collect::<Vec<_>>();
                    for loc in crate::lspfmt::format_locations(&Value::Array(locs), cwd, 100) {
                        lines.push(format!("{}  {loc}", from["name"].as_str().unwrap_or("")));
                    }
                } else {
                    let to = &c["to"];
                    let locs = crate::lspfmt::format_locations(
                        &json!({"uri": to["uri"], "range": to["selectionRange"]}),
                        cwd,
                        100,
                    );
                    if let Some(loc) = locs.first() {
                        lines.push(format!("{}  {loc}", to["name"].as_str().unwrap_or("")));
                    }
                }
            }
            if lines.is_empty() {
                none(&op.replace('_', " "))
            } else {
                crate::tools::text(lines.join("\n"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn npm_shim_only_when_present() {
        let dir = std::env::temp_dir().join(format!("tango-lsp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(npm_bin_command(
            &dir.to_string_lossy(),
            "typescript-language-server",
            &["--stdio"]
        )
        .is_none());
        if cfg!(windows) {
            // npm's layout without shims: the package directory with its package.json and the
            // script the `bin` field names — behind two neighbors that are not the package
            let mods = dir.join("node_modules");
            std::fs::create_dir_all(mods.join("0-no-manifest")).unwrap();
            std::fs::create_dir_all(mods.join("a-other")).unwrap();
            std::fs::write(mods.join("a-other/package.json"), r#"{"name":"a-other"}"#).unwrap();
            // scoped, so the first candidate (node_modules/<name>) is not a package at all
            let pkg = mods.join("@scope/typescript-language-server");
            std::fs::create_dir_all(&pkg).unwrap();
            std::fs::write(
                pkg.join("package.json"),
                r#"{"name":"@scope/typescript-language-server","bin":"cli.js"}"#,
            )
            .unwrap();
            std::fs::write(pkg.join("cli.js"), "").unwrap();
        } else {
            std::fs::create_dir_all(dir.join("node_modules/.bin")).unwrap();
            std::fs::write(
                dir.join("node_modules/.bin/typescript-language-server"),
                "#!/bin/sh\nexit 0\n",
            )
            .unwrap();
        }
        let got = npm_bin_command(
            &dir.to_string_lossy(),
            "typescript-language-server",
            &["--stdio"],
        );
        assert!(got.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn roots() {
        let dir = std::env::temp_dir().join(format!("tango-lsp-root-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        let f = dir.join("sub/a.ts");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(
            find_root(&f.to_string_lossy(), &["package.json"], None),
            dir.to_string_lossy()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
