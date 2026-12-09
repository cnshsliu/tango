//! The client side of `tango serve`: start the process, send commands, take its lines.
//!
//! One implementation for every face that drives a serve child — the TUI, the ACP adapter
//! (`tango acp`), a desktop shell. It knows the transport and nothing about what the frames
//! mean: a line of stdout is handed over as it came, a command is written as it is given.
//!
//! ```text
//! let (tx, rx) = mpsc::channel();
//! let mut serve = Child::spawn(&Spec::default(), tx)?;
//! let id = serve.command("status", vec![]);
//! serve.notify(r#"{"cmd":"interrupt"}"#);
//! // rx yields Line::Out(json) / Line::Err(text), then Line::Gone when the child exits
//! ```
use serde_json::{Map, Value, json};

pub mod frame;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child as Process, Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

/// What a serve child prints, one item per line; `Gone` is last.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// a protocol frame, exactly as the child wrote it (stdout is protocol-only)
    Out(String),
    /// a human log line (serve's diagnostics go to stderr)
    Err(String),
    /// the child's stdout closed: it is exiting or has exited
    Gone,
}

/// Where the lines go. Anything that cannot be sent to is dropped on the floor: the reader
/// threads stop once the receiver is gone.
pub type Lines = Sender<Line>;

/// Which serve to start. `bin` is the tango executable (`TANGO_BIN`, which may carry
/// arguments — see [`split_bin`]); None reads the variable, and falls back to `tango` on PATH.
#[derive(Default)]
pub struct Spec<'a> {
    pub bin: Option<&'a str>,
    /// open this session instead of a new one (serve reads it as `TANGO_RESUME`)
    pub resume: Option<&'a str>,
    /// the permission mode of a respawn: `confirm`, `ask`, `auto` or `readonly`
    pub mode: Option<&'a str>,
    /// the model pin carried into a respawn
    pub model: Option<&'a str>,
    /// the working directory serve runs in (its session directory); None inherits ours
    pub cwd: Option<&'a Path>,
}

/// Split a `TANGO_BIN` value into program and arguments. A part may be double-quoted: a
/// Windows install lives under `C:\Program Files`, or in a user directory with a space in its
/// name, and the launcher quotes such paths when it writes the variable.
pub fn split_bin(bin: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in bin.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// A running `tango serve`: its stdin to write to, the process to end.
pub struct Child {
    process: Process,
    inner: Client<Stdin>,
}

/// Numbered commands over something that takes a line.
pub struct Client<S: LineSink> {
    sink: S,
    next_id: u64,
}

/// What a command is written through: the child's stdin, or a test's list.
pub trait LineSink {
    fn write_line(&mut self, line: &str);
}

pub struct Stdin(std::process::ChildStdin);

impl LineSink for Stdin {
    fn write_line(&mut self, line: &str) {
        let _ = writeln!(self.0, "{line}");
        let _ = self.0.flush();
    }
}

impl<S: LineSink> Client<S> {
    /// `first_id` is where the numbering starts (a face may give each serve it starts its own
    /// range, so a late answer from a replaced child is recognisable).
    pub fn new(sink: S, first_id: u64) -> Self {
        Client {
            sink,
            next_id: first_id,
        }
    }

    /// Send a command that expects a `result` frame; returns the id it will answer with.
    pub fn command(&mut self, cmd: &str, extra: Vec<(&str, Value)>) -> u64 {
        self.next_id += 1;
        let mut v = json!({ "id": self.next_id, "cmd": cmd });
        if let Some(m) = v.as_object_mut() {
            put_all(m, extra);
        }
        self.send_line(&v.to_string());
        self.next_id
    }

    /// Build a command's frame without sending it (tests and adapters that queue it).
    pub fn frame(&self, cmd: &str, extra: Vec<(&str, Value)>) -> Value {
        let mut v = json!({ "cmd": cmd });
        if let Some(m) = v.as_object_mut() {
            put_all(m, extra);
        }
        v
    }

    /// A frame that carries no id (interrupt, a permission answer).
    pub fn notify(&mut self, frame: &Value) {
        self.send_line(&frame.to_string());
    }

    pub(crate) fn send_line(&mut self, line: &str) {
        self.sink.write_line(line);
    }
}

fn put_all(m: &mut Map<String, Value>, extra: Vec<(&str, Value)>) {
    for (k, val) in extra {
        m.insert(k.into(), val);
    }
}

impl Child {
    /// Start `tango serve` and read it on two threads until it exits.
    pub fn spawn(spec: &Spec, tx: Lines) -> std::io::Result<Self> {
        let bin = spec
            .bin
            .map(String::from)
            .or_else(|| std::env::var("TANGO_BIN").ok())
            .unwrap_or_else(|| "tango".into());
        let parts = split_bin(&bin);
        let mut cmd = Command::new(parts.first().map(String::as_str).unwrap_or("tango"));
        for a in parts.iter().skip(1) {
            cmd.arg(a);
        }
        cmd.arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = spec.cwd {
            cmd.current_dir(dir);
        }
        if let Some(id) = spec.resume {
            cmd.env("TANGO_RESUME", id);
        } else if spec.mode.is_some() {
            // a respawn for a new session: without this the child would reopen the old one
            cmd.env_remove("TANGO_RESUME");
        }
        if let Some(m) = spec.mode {
            cmd.env("TANGO_MODE", m);
            match spec.model {
                Some(id) => cmd.env("TANGO_MODEL", id),
                None => cmd.env_remove("TANGO_MODEL"),
            };
        }
        Self::start(cmd, tx)
    }

    /// The same, over a command the caller built (a test's stand-in, a differently named
    /// binary). The command must already carry `serve` where it needs it.
    pub fn start(mut cmd: Command, tx: Lines) -> std::io::Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = cmd.spawn()?;
        let stdin = process.stdin.take().unwrap();
        let stdout = process.stdout.take().unwrap();
        let stderr = process.stderr.take().unwrap();
        let tx_err = tx.clone();
        thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                let l = line.trim_end();
                if !l.is_empty() && tx.send(Line::Out(l.to_string())).is_err() {
                    return;
                }
                line.clear();
            }
            let _ = tx.send(Line::Gone);
        });
        thread::spawn(move || {
            let tx = tx_err;
            let mut r = BufReader::new(stderr);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                let l = line.trim_end();
                if !l.is_empty() && tx.send(Line::Err(l.to_string())).is_err() {
                    return;
                }
                line.clear();
            }
        });
        Ok(Self {
            process,
            inner: Client::new(Stdin(stdin), 0),
        })
    }

    /// The process id of the serve child.
    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    /// True once the child has exited (and been reaped by that check).
    pub fn exited(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(Some(_)))
    }

    pub fn command(&mut self, cmd: &str, extra: Vec<(&str, Value)>) -> u64 {
        self.inner.command(cmd, extra)
    }

    pub fn notify(&mut self, frame: &Value) {
        self.inner.notify(frame);
    }

    /// A frame already serialized (a face that keeps its own numbering and record).
    pub fn send_line(&mut self, line: &str) {
        self.inner.send_line(line);
    }

    /// Ask serve to close the session (SessionEnd hooks run there), then wait up to `grace`
    /// for it to exit. What is still alive afterwards is killed when this is dropped.
    pub fn shutdown(&mut self, reason: &str, grace: Duration) {
        self.notify(&json!({ "cmd": "shutdown", "reason": reason }));
        self.shutdown_after(grace);
    }

    /// Wait up to `grace` for a child that was already asked to shut down.
    pub fn shutdown_after(&mut self, grace: Duration) {
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline {
            if self.exited() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.process.kill();
        // reap it: an unreaped child stays a zombie, and the next serve's lock check
        // (`kill(pid, 0)`) treats a zombie as a live concurrent session
        let _ = self.process.wait();
    }
}

/// The tango binary a client should start: `TANGO_BIN`, else `tango` on PATH.
pub fn default_bin() -> PathBuf {
    PathBuf::from(std::env::var("TANGO_BIN").unwrap_or_else(|_| "tango".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorded(Vec<String>);

    impl LineSink for Recorded {
        fn write_line(&mut self, line: &str) {
            self.0.push(line.to_string());
        }
    }

    #[test]
    fn tango_bin_parts_may_be_quoted() {
        assert_eq!(split_bin("node /opt/t/bin/tango.js"), ["node", "/opt/t/bin/tango.js"]);
        assert_eq!(split_bin("tango"), ["tango"]);
        assert_eq!(split_bin("  "), Vec::<String>::new());
        assert_eq!(
            split_bin(r#""C:\Program Files\nodejs\node.exe" "C:\Users\L Wang\tango\bin\tango.js""#),
            [r"C:\Program Files\nodejs\node.exe", r"C:\Users\L Wang\tango\bin\tango.js"]
        );
    }

    /// Commands are numbered from where the face starts them, extras are fields, notifications
    /// carry no id.
    #[test]
    fn commands_are_numbered_and_written_as_one_line_each() {
        let mut c = Client::new(Recorded::default(), 7_000_000);
        let id = c.command("prompt", vec![("text", json!("hi"))]);
        assert_eq!(id, 7_000_001);
        c.notify(&json!({ "cmd": "interrupt" }));
        let sent = c.sink.0.clone();
        assert_eq!(sent.len(), 2);
        let first: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(first, json!({"id": 7_000_001, "cmd": "prompt", "text": "hi"}));
        assert!(!sent[0].contains('\n'), "one frame, one line");
        let second: Value = serde_json::from_str(&sent[1]).unwrap();
        assert_eq!(second, json!({"cmd": "interrupt"}));
        assert!(second.get("id").is_none());
    }

    /// A built frame has no id: an adapter may queue it and number it later.
    #[test]
    fn a_built_frame_has_no_id() {
        let c = Client::new(Recorded::default(), 0);
        let f = c.frame("status", vec![]);
        assert_eq!(f, json!({"cmd": "status"}));
        assert!(c.sink.0.is_empty(), "building sends nothing");
    }

    /// A real child: its stdout lines arrive as Out, its stderr as Err, and Gone is last.
    #[cfg(unix)]
    #[test]
    fn a_child_s_lines_arrive_in_order_and_end_with_gone() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo one; echo log >&2; read x; echo \"got $x\""]);
        let mut child = Child::start(cmd, tx).unwrap();
        // stdout and stderr are two pipes read on two threads: no order between them
        let mut first = vec![
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ];
        first.sort_by_key(|l| matches!(l, Line::Err(_)));
        assert_eq!(first, vec![Line::Out("one".into()), Line::Err("log".into())]);
        child.notify(&json!({"cmd": "x"}));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Line::Out("got {\"cmd\":\"x\"}".into())
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Line::Gone);
        // Gone is stdout closing; the process may need a moment more to be reapable
        let t = std::time::Instant::now();
        while !child.exited() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(child.exited(), "the child left on its own");
    }

    /// Drop kills and reaps: an unreaped child would read as a live session to the next serve.
    #[cfg(unix)] // `kill -0` is how it looks for the zombie
    #[test]
    fn dropping_the_child_reaps_it() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut cmd = Command::new("/bin/cat");
        let child = Child::start(cmd, tx).unwrap();
        let pid = child.pid().to_string();
        drop(child);
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!alive.success(), "child {pid} was killed but not reaped (zombie)");
    }

    /// shutdown asks first and gives up after the grace period; the child is still ours to kill.
    #[cfg(unix)]
    #[test]
    fn shutdown_waits_for_the_grace_then_returns() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut cmd = Command::new("/bin/sh");
        // reads the shutdown frame and goes: the polite path
        cmd.args(["-c", "read x; exit 0"]);
        let mut polite = Child::start(cmd, tx).unwrap();
        let t0 = std::time::Instant::now();
        polite.shutdown("exit", Duration::from_secs(5));
        assert!(polite.exited() && t0.elapsed() < Duration::from_secs(3));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), Line::Gone);
        // never reads: shutdown returns when the grace is over
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30");
        let mut stubborn = Child::start(cmd, tx).unwrap();
        let t0 = std::time::Instant::now();
        stubborn.shutdown("exit", Duration::from_millis(200));
        assert!(t0.elapsed() < Duration::from_secs(2) && !stubborn.exited());
    }
}
