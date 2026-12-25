use serde_json::{Value, json};
use std::time::Duration;
#[cfg(test)] // the mock's stand-in child
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;

/// Everything the main loop receives: protocol frames, child stderr, and terminal input.
/// Server/Gone carry the child epoch so frames from a killed serve (after a session
/// switch) can be filtered out before they reach the app.
pub enum Event {
    Server(u64, tango_client::frame::Frame),
    Stderr(String),
    Key(crossterm::event::KeyEvent),
    Mouse(crossterm::event::MouseEvent),
    Resized(u16, u16),
    /// bracketed paste: the whole clipboard as one event, newlines kept, never "Enter"
    Paste(String),
    Gone(u64), // the serve child of this epoch exited
    /// once a second, so elapsed timers / rotating tips redraw during silent turns
    Tick,
}

/// Owns the `tango serve` child process: JSONL out, frames in.
///
/// The process, its reader threads and the line framing are `tango_client::Child` (shared with
/// the other faces of serve); this adds what is the TUI's own: the event lane with the child's
/// epoch on every frame, and per-epoch request numbering.
pub struct Serve {
    /// None only once the child has been taken by a session switch; it is always Some here
    child: Option<tango_client::Child>,
    next_id: u64,
    pub epoch: u64,
    #[cfg(test)]
    pub sent: Vec<String>,
}

impl Serve {
    /// `resume` is injected as TANGO_RESUME so the child opens that session instead of a new one;
    /// `mode` is set only on respawns (None on the first spawn keeps the launch environment).
    pub fn spawn(
        tx: Sender<Event>,
        epoch: u64,
        resume: Option<&str>,
        mode: Option<&str>,
        model: Option<&str>,
    ) -> std::io::Result<Self> {
        let (lines, rx) = std::sync::mpsc::channel::<tango_client::Line>();
        let child = tango_client::Child::spawn(
            &tango_client::Spec {
                bin: None,
                resume,
                mode,
                model,
                cwd: None,
            },
            lines,
        )?;
        // the frames cross onto the TUI's lane with the epoch stamped: a killed serve's late
        // output is filtered out before it reaches the app
        thread::spawn(move || {
            while let Ok(line) = rx.recv() {
                let event = match line {
                    tango_client::Line::Out(l) => match serde_json::from_str::<Value>(&l) {
                        Ok(v) => Some(Event::Server(epoch, v.into())),
                        Err(_) => None,
                    },
                    tango_client::Line::Err(l) => Some(Event::Stderr(l)),
                    tango_client::Line::Gone => Some(Event::Gone(epoch)),
                };
                match event {
                    Some(e) => {
                        if tx.send(e).is_err() {
                            return; // main loop gone
                        }
                    }
                    // a line of stdout that is not JSON: stdout is protocol-only, drop it
                    None => {}
                }
            }
        });
        Ok(Self {
            child: Some(child),
            next_id: epoch * 1_000_000,
            epoch,
            #[cfg(test)]
            sent: Vec::new(),
        })
    }

    #[cfg(test)] // the test checks that the child is reaped
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map(|c| c.pid()).unwrap_or(0)
    }

    #[cfg(test)]
    pub fn mock() -> Self {
        // a child that says nothing and never leaves until it is killed
        #[cfg(unix)]
        let mut command = Command::new("cat");
        #[cfg(windows)]
        let mut command = Command::new("cmd");
        #[cfg(windows)]
        command.args(["/c", "pause"]);
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let (tx, _rx) = std::sync::mpsc::channel();
        let child = tango_client::Child::start(command, tx).unwrap();
        Self {
            child: Some(child),
            next_id: 0,
            epoch: 0,
            sent: Vec::new(),
        }
    }

    /// Send a command that expects a `result` frame; returns its id.
    pub fn command(&mut self, cmd: &str, extra: Vec<(&str, Value)>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let mut v = json!({ "id": id, "cmd": cmd });
        if let Some(m) = v.as_object_mut() {
            for (k, val) in extra {
                m.insert(k.into(), val);
            }
        }
        self.write_line(&v.to_string());
        id
    }

    /// Fire-and-forget frames: interrupt and permission answers carry no id.
    pub fn notify(&mut self, frame: Value) {
        self.write_line(&frame.to_string());
    }

    fn write_line(&mut self, line: &str) {
        #[cfg(test)]
        self.sent.push(line.to_string());
        if let Some(c) = self.child.as_mut() {
            c.send_line(line);
        }
    }
}

impl Serve {
    /// Ask serve to close the session (SessionEnd hooks run there), then wait a short grace
    /// period for it to exit. Drop still kills whatever is left. With `discard` (`"trash"` or
    /// `"purge"`), serve also moves the session file to the recycle bin or deletes it once the
    /// session is closed and its lock released.
    pub fn shutdown(&mut self, reason: &str) {
        self.shutdown_with(reason, None);
    }

    pub fn shutdown_with(&mut self, reason: &str, discard: Option<&str>) {
        let mut v = json!({ "cmd": "shutdown", "reason": reason });
        if let Some(d) = discard {
            v["discard"] = json!(d);
        }
        self.write_line(&v.to_string());
        #[cfg(not(test))]
        if let Some(c) = self.child.as_mut() {
            c.shutdown_after(Duration::from_millis(3000));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tango_client::frame::Frame;

    /// The real path, with a stand-in binary: frames come back as Server events, stderr as
    /// Stderr, and what the TUI writes reaches the child's stdin.
    #[cfg(unix)]
    #[test]
    fn a_spawned_serves_frames_reach_the_event_lane() {
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV.lock().unwrap();
        let d = std::env::temp_dir().join(format!("tango-serve-lane-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let script = d.join("fake-tango");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '{\"type\":\"hello\",\"sessionId\":\"%s\"}\\n' \"$*\"\necho a log >&2\nread line\necho \"$line\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let saved = std::env::var_os("TANGO_BIN");
        // no other test spawns a serve, and the guard above keeps the variable ours
        unsafe { std::env::set_var("TANGO_BIN", &script) };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut serve = Serve::spawn(tx, 3, None, None, None).unwrap();
        // stdout and stderr are read on two threads: the log line may beat the hello
        let (mut hello, mut log) = (None, None);
        while hello.is_none() || log.is_none() {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Server(epoch, v) => hello = Some((epoch, v)),
                Event::Stderr(l) => log = Some(l),
                _ => panic!("unexpected event"),
            }
        }
        let (epoch, f) = hello.unwrap();
        assert_eq!(epoch, 3);
        let Frame::Hello(h) = f else { panic!("{f:?}") };
        assert_eq!(h.session_id.as_deref(), Some("serve"), "the subcommand is the client's to add");
        assert_eq!(log.as_deref(), Some("a log"));
        // commands are numbered from the epoch, and the child reads them
        let id = serve.command("status", vec![]);
        assert_eq!(id, 3_000_001);
        let echo = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let Event::Server(_, Frame::Unknown { raw, .. }) = &echo else { panic!("unexpected event") };
        assert_eq!(raw["cmd"], "status", "{raw}");
        drop(serve);
        unsafe {
            match saved {
                Some(v) => std::env::set_var("TANGO_BIN", v),
                None => std::env::remove_var("TANGO_BIN"),
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)] // `kill -0` is how it looks for the zombie
    #[test]
    fn dropping_serve_reaps_the_child() {
        let serve = Serve::mock();
        let pid = serve.pid().to_string();
        drop(serve);
        // `kill -0` succeeds on a zombie; it must fail once the child is reaped
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            !alive.success(),
            "serve child {pid} was killed but not reaped (zombie)"
        );
    }

    #[test]
    fn shutdown_frames_carry_discard_only_when_asked() {
        let mut serve = Serve::mock();
        serve.shutdown("exit");
        serve.shutdown_with("exit", Some("trash"));
        serve.shutdown_with("exit", Some("purge"));
        let seen: Vec<serde_json::Value> = serve
            .sent
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(seen[0]["cmd"], "shutdown");
        assert!(seen[0].get("discard").is_none(), "{}", seen[0]);
        assert_eq!(seen[1]["discard"], "trash", "{}", seen[1]);
        assert_eq!(seen[2]["discard"], "purge", "{}", seen[2]);
        assert_eq!(seen[2]["reason"], "exit");
    }
}
