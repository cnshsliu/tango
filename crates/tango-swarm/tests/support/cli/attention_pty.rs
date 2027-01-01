//! Isolated interactive Unix PTY regression for the attention-first Swarm TUI
//! workflow (plan: docs/superpowers/plans/2027-01-01-swarm-attention.md, Task 7).
//!
//! UNCOMMITTED on purpose: the host integration (swarm_tui.rs inspect/confirm
//! wiring) is landing separately; the coordinator re-runs
//! `cargo test -p tango-swarm --test cli attention_` after integration. The
//! negative control (pre-feature binary via ATTENTION_BASE) already ran and
//! failed as required, so the override is removed.
//!
//! Test contract (what "green" must prove):
//! 1. `attention_two_projects_pty` — two isolated fixture swarms; the second
//!    carries one pending approval (`scope: "fixture only"`). On a real 100x24
//!    PTY the Attention queue must show the `Needs your attention` heading and
//!    the pending row as scope + project name only — never the full approval
//!    ID. Enter opens the approval detail (full ID + scope re-rendered); `a`
//!    opens the `Confirm APPROVE` dialog; Esc cancels with a rendered
//!    `Decision cancelled` and no mutation; `a` + `y` decides exactly that
//!    approval (one `approval.decided` audit event for the second project,
//!    none for the first, rendered `→ approved`), and `0` returns to a fresh
//!    `No decisions needed` empty state. Teardown kills only the fixture TUI
//!    child and stops only the fixture Runtime.
//! 2. `attention_pty_removal_guard_blocks_stale_confirm` — with two pending
//!    approvals, Enter + `a` opens the confirmation on the focused (first)
//!    approval; resolving it out-of-band through a separate client must render
//!    `Request changed` (the pinned confirmation is invalidated by the fresh
//!    evidence) before the stale `y` is sent: the surviving approval must not
//!    be decided and no extra `approval.decided` event may appear.
//!
//! Every synchronization point waits for a concrete rendered string on the
//! bounded screen/poll loops below — no blind sleeps, no silence-only checks.
//!
//! Deliberately NOT covered here (per assignment): terminal screenshots
//! (`/tmp/tango-attention-shots`), the interrupted-read/reconnect scenario,
//! and any docs/product-direction updates.

use super::common::{wait_until, TestRoot};
use super::{bin, run, text};
use serde_json::{json, Value};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tango_swarm::client::Client;
use tango_swarm::paths::SwarmRoot;

const HEADING: &str = "Needs your attention";
const SCOPE: &str = "fixture only";
const EMPTY: &str = "No decisions needed";
/// Confirmation dialog title once `a` is pressed inside the approval detail.
const CONFIRM_APPROVE: &str = "Confirm APPROVE";
/// Rendered proof that Esc cancelled the dialog without sending.
const DECISION_CANCELLED: &str = "Decision cancelled";
/// Rendered proof that a stale/invalidated confirmation was not sent.
const REQUEST_CHANGED: &str = "Request changed";
/// Successful `approval.decide` result line (`Approval … → approved`).
const APPROVED: &str = "→ approved";
const SCREEN_TIMEOUT: Duration = Duration::from_secs(30);
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
const SETTLE: Duration = Duration::from_secs(1);
/// Cap retained scrollback so presence searches stay cheap on long runs.
const CAP: usize = 1 << 18;

/// Real terminal on a Unix pseudo-terminal. Presence checks run against the
/// accumulated output of every frame ever drawn, so incremental partial
/// redraws (cursor-positioned line rewrites) cannot hide a visible string;
/// absence checks run only on bytes captured after an explicit watermark, so
/// stale earlier frames cannot fake removal.
struct Pty {
    master: std::fs::File,
    child: Child,
    buf: Vec<u8>,
    watermark: usize,
}

impl Pty {
    fn spawn(exe: &Path, home: &Path, root: &SwarmRoot) -> Self {
        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        // 100x24 as required by the plan, applied atomically with openpty.
        let mut ws = libc::winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
        let master = unsafe { std::fs::File::from_raw_fd(master_fd) };
        let slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
        let flags = unsafe { libc::fcntl(master_fd, libc::F_GETFL, 0) };
        assert_ne!(flags, -1, "fcntl(F_GETFL) failed");
        assert_ne!(
            unsafe { libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            -1,
            "fcntl(F_SETFL O_NONBLOCK) failed"
        );
        let child = Command::new(exe)
            .args(["tui", "--root"])
            .arg(root.path())
            .env("TANGO_HOME", home)
            .env("TERM", "xterm-256color")
            .stdin(std::process::Stdio::from(slave.try_clone().unwrap()))
            .stdout(std::process::Stdio::from(slave.try_clone().unwrap()))
            .stderr(std::process::Stdio::from(slave))
            .spawn()
            .expect("spawn interactive tui");
        // The parent must not keep a slave copy open: EOF/EIO on the master
        // (child exit) is how `wait_for` detects a dead TUI.
        Self { master, child, buf: Vec::new(), watermark: 0 }
    }

    fn drain(&mut self) {
        let mut chunk = [0u8; 8192];
        loop {
            let n = unsafe {
                libc::read(
                    self.master.as_raw_fd(),
                    chunk.as_mut_ptr() as *mut libc::c_void,
                    chunk.len(),
                )
            };
            if n <= 0 {
                break; // EAGAIN: no more data right now (or slave closed).
            }
            self.buf.extend_from_slice(&chunk[..n as usize]);
            if self.buf.len() > CAP {
                let cut = self.buf.len() - CAP;
                self.buf.drain(..cut);
                self.watermark = self.watermark.saturating_sub(cut);
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.master
            .write_all(bytes)
            .and_then(|()| self.master.flush())
            .expect("write to pty master");
    }

    /// Everything drawn so far, ANSI escapes stripped (tolerant of
    /// incremental redraw: any frame containing `needle` matches).
    fn transcript(&mut self) -> String {
        self.drain();
        strip_ansi(&String::from_utf8_lossy(&self.buf))
    }

    /// Bytes drawn since the last `reset_capture`.
    fn window(&mut self) -> String {
        self.drain();
        let start = self.watermark.min(self.buf.len());
        strip_ansi(&String::from_utf8_lossy(&self.buf[start..]))
    }

    fn reset_capture(&mut self) {
        self.watermark = self.buf.len();
    }

    fn tail(&mut self) -> String {
        let t = self.transcript();
        t.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect()
    }

    /// Poll the drawn frames for a concrete string, bounded by `timeout`.
    fn wait_for(&mut self, needle: &str, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        loop {
            if self.transcript().contains(needle) {
                return Ok(());
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!(
                    "tui exited ({status}) while waiting for {needle:?}\ntail:\n{}",
                    self.tail()
                ));
            }
            if start.elapsed() > timeout {
                return Err(format!(
                    "timed out after {timeout:?} waiting for {needle:?}\ntail:\n{}",
                    self.tail()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Require `needle` to stay absent from post-watermark output for `settle`
    /// of continuous time, bounded by `timeout`.
    fn settle_absent(&mut self, needle: &str, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        let quiet = Instant::now();
        loop {
            if self.window().contains(needle) {
                return Err(format!(
                    "{needle:?} re-observed in fresh output after removal\nwindow tail:\n{}",
                    self.tail()
                ));
            }
            if quiet.elapsed() >= SETTLE {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(format!("{needle:?} kept reappearing within {timeout:?}"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Only the fixture TUI child; the Runtime is stopped by FixtureGuard.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stops the fixture Runtime and proves it is gone. Lives in a Drop impl so a
/// panicking assertion cannot strand a live server against the fixture root.
struct FixtureGuard {
    home: PathBuf,
    root: SwarmRoot,
}

impl Drop for FixtureGuard {
    fn drop(&mut self) {
        let _ = Command::new(bin())
            .arg("stop")
            .arg("--root")
            .arg(self.root.path())
            .env("TANGO_HOME", &self.home)
            .stdin(std::process::Stdio::null())
            .output();
        wait_until(
            || !self.root.runtime_meta().exists(),
            Duration::from_secs(10),
        );
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    let u = c as u32;
                    if (0x40..=0x7e).contains(&u) {
                        break; // CSI final byte
                    }
                }
            }
            Some(']') => {
                chars.next();
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if c == '\x07' || (prev == '\x1b' && c == '\\') {
                        break;
                    }
                    prev = c;
                }
            }
            _ => {
                chars.next(); // two-character escape
            }
        }
    }
    out
}

fn approval_status(c: &Client, id: &str) -> String {
    let list = c.request("approval.list", json!({})).unwrap();
    list["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["approvalId"] == id)
        .map(|a| a["status"].as_str().unwrap_or("?").to_string())
        .unwrap_or_else(|| "missing".to_string())
}

fn decided_events(c: &Client, swarm_id: &str) -> Vec<Value> {
    c.request(
        "audit.query",
        json!({"strictScope": true, "swarmId": swarm_id, "limit": 500}),
    )
    .unwrap()["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "approval.decided")
        .cloned()
        .collect()
}

fn create_swarm(home: &Path, root: &SwarmRoot, goal: &str) -> String {
    let out = run(
        home,
        root,
        &["swarm", "create", "--goal", goal, "--autonomy", "guarded", "--budget", "10"],
    );
    assert!(out.status.success(), "{}", text(&out));
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn request_approval(c: &Client, swarm_id: &str, scope: &str) -> String {
    let ap = c
        .request(
            "approval.request",
            json!({
                "swarmId": swarm_id,
                "kind": "read",
                "scope": scope,
                "reason": "inspect report",
                "grantType": "one-time",
            }),
        )
        .unwrap();
    let id = ap["approvalId"].as_str().unwrap_or("").to_owned();
    assert!(!id.is_empty(), "approval.request returned no id: {ap}");
    id
}

#[test]
fn attention_two_projects_pty() {
    let t = TestRoot::new("attention-pty");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let guard = FixtureGuard { home: home.clone(), root: root.clone() };

    let first = create_swarm(&home, &root, "Unaffected project");
    let second = create_swarm(&home, &root, "Needs owner");
    assert_ne!(first, second);
    let c = Client::connect_local(&root).unwrap();
    let approval_id = request_approval(&c, &second, SCOPE);

    let mut pty = Pty::spawn(Path::new(bin()), &home, &root);

    // Positive evidence first: heading and the pending row must be visible
    // (scope + project name) before we assert anything about the empty state.
    pty.wait_for(HEADING, SCREEN_TIMEOUT).unwrap();
    pty.wait_for(SCOPE, SCREEN_TIMEOUT).unwrap();
    pty.wait_for("Needs owner", SCREEN_TIMEOUT).unwrap();
    pty.reset_capture();
    // The queue row must identify the project by name, never by full
    // approval ID; the full ID only appears in the Enter-opened detail.
    pty.settle_absent(&approval_id, STEP_TIMEOUT)
        .unwrap_or_else(|e| panic!("full approval id leaked into the queue: {e}"));
    pty.settle_absent(EMPTY, STEP_TIMEOUT)
        .unwrap_or_else(|e| panic!("empty state shown while approval is pending: {e}"));

    // Enter opens the approval detail for the focused decision: the full ID
    // and the second project's scope must be re-rendered.
    pty.reset_capture();
    pty.send(b"\r");
    pty.wait_for(&approval_id, STEP_TIMEOUT).unwrap();
    pty.wait_for(SCOPE, STEP_TIMEOUT).unwrap();

    // `a` opens the confirmation; Esc cancels and must render the proof.
    pty.send(b"a");
    pty.wait_for(CONFIRM_APPROVE, STEP_TIMEOUT).unwrap();
    pty.send(b"\x1b");
    pty.wait_for(DECISION_CANCELLED, STEP_TIMEOUT).unwrap();
    // The cancel must not have mutated anything on either project.
    assert_eq!(approval_status(&c, &approval_id), "pending");
    assert!(decided_events(&c, &second).is_empty());
    assert!(decided_events(&c, &first).is_empty());

    // `a` then `y` confirms: wait for the rendered success, then verify
    // exactly one decision for this approval on the second project, none on
    // the first.
    pty.send(b"a");
    pty.wait_for(CONFIRM_APPROVE, STEP_TIMEOUT).unwrap();
    pty.send(b"y");
    pty.wait_for(APPROVED, SCREEN_TIMEOUT).unwrap();
    assert_ne!(approval_status(&c, &approval_id), "pending");
    let second_decisions = decided_events(&c, &second);
    assert_eq!(
        second_decisions
            .iter()
            .filter(|e| e["payload"]["approvalId"] == approval_id)
            .count(),
        1,
        "expected exactly one approval.decided for {approval_id}: {second_decisions:?}"
    );
    assert!(
        decided_events(&c, &first).is_empty(),
        "unaffected project must not receive any decision event"
    );

    // Back on Attention with fresh coverage, the decided item is gone for good.
    pty.send(b"0");
    pty.wait_for(EMPTY, STEP_TIMEOUT).unwrap();
    pty.reset_capture();
    pty.settle_absent(&approval_id, STEP_TIMEOUT).unwrap();
    pty.settle_absent(SCOPE, STEP_TIMEOUT).unwrap();

    drop(pty);
    drop(c);
    drop(guard);
    assert!(!root.runtime_meta().exists(), "fixture runtime still live");
}

#[test]
fn attention_pty_removal_guard_blocks_stale_confirm() {
    let t = TestRoot::new("attention-pty-guard");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    let root = SwarmRoot::at(&t.path);
    let guard = FixtureGuard { home: home.clone(), root: root.clone() };

    let first = create_swarm(&home, &root, "First project");
    let second = create_swarm(&home, &root, "Second project");
    let c = Client::connect_local(&root).unwrap();
    // `first` is created (and thus listed) before `second`; with identical
    // kinds the older approval sorts first and is the initially focused row.
    let first_approval = request_approval(&c, &first, "fixture only first");
    let second_approval = request_approval(&c, &second, SCOPE);

    let mut pty = Pty::spawn(Path::new(bin()), &home, &root);
    pty.wait_for(HEADING, SCREEN_TIMEOUT).unwrap();
    pty.wait_for("fixture only first", SCREEN_TIMEOUT).unwrap();
    pty.wait_for(SCOPE, SCREEN_TIMEOUT).unwrap();

    // Enter opens the focused (first) approval's detail; `a` opens the
    // confirmation and must be observed open before anything else happens.
    pty.send(b"\r");
    pty.wait_for(&first_approval, STEP_TIMEOUT).unwrap();
    pty.wait_for("fixture only first", STEP_TIMEOUT).unwrap();
    pty.send(b"a");
    pty.wait_for(CONFIRM_APPROVE, STEP_TIMEOUT).unwrap();

    // Resolve the pinned approval out-of-band through a separate client. The
    // fresh evidence must invalidate the open confirmation and render
    // `Request changed` BEFORE the stale `y` is sent.
    c.request(
        "approval.decide",
        json!({
            "approvalId": first_approval,
            "approved": true,
            "decidedBy": "out-of-band-operator",
            "reason": "resolved elsewhere",
        }),
    )
    .unwrap();
    pty.wait_for(REQUEST_CHANGED, SCREEN_TIMEOUT)
        .unwrap_or_else(|e| panic!("stale confirmation was not invalidated by fresh evidence: {e}"));
    pty.send(b"y");

    // The surviving approval on the other project must be untouched, and the
    // only decision event anywhere is the out-of-band one.
    assert_eq!(approval_status(&c, &second_approval), "pending");
    assert_eq!(approval_status(&c, &first_approval), "approved");
    let second_decisions = decided_events(&c, &second);
    assert!(
        second_decisions.is_empty(),
        "stale confirm must not decide the reordered approval: {second_decisions:?}"
    );
    let first_decisions = decided_events(&c, &first);
    assert_eq!(first_decisions.len(), 1, "exactly the out-of-band decision: {first_decisions:?}");
    assert_eq!(
        first_decisions[0]["payload"]["decidedBy"],
        "out-of-band-operator",
        "no second (TUI) mutation may appear: {first_decisions:?}"
    );

    drop(pty);
    drop(c);
    drop(guard);
    assert!(!root.runtime_meta().exists(), "fixture runtime still live");
}
