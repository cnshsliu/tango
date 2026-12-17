//! Running a full-screen child (the editor) with the terminal, the way a shell runs a job.
//!
//! Two things have to be true while the editor owns the tty:
//!
//! - **It runs in its own process group.** Sharing Tango's group means a Ctrl+Z in the editor
//!   sends SIGTSTP to the whole group, so the TUI stops too — the session reads as `suspended`
//!   with no key pressed in Tango itself. With its own group the editor stops alone.
//! - **It is the terminal's foreground group while it runs**, and Tango takes that back when it
//!   exits. A process that is in the background and reads stdin is stopped by SIGTTIN; a process
//!   that is in the background and calls `tcsetpgrp` is stopped by SIGTTOU. Ignoring SIGTTOU
//!   first is what makes the handover safe, and it is what a shell does before it hands a job
//!   the terminal.
//!
//! A stopped editor is not a hanging Tango: it is read as "the person backed out", the editor is
//! terminated, and the caller sees an ordinary success with no changes — there is no shell here to
//! `fg` it, so leaving it stopped would strand both the editor and the UI.

use std::io;
use std::process::{Command, ExitStatus};

/// Ignoring SIGTTOU lets a process that is not currently the foreground group call `tcsetpgrp`
/// without being stopped by its own call.
#[cfg(unix)]
fn allow_tcsetpgrp() {
    unsafe { libc::signal(libc::SIGTTOU, libc::SIG_IGN) };
}

/// Take the terminal back for this process's group. Silent no-op without a terminal (stdin is a
/// pipe or a file), which is every run that is not interactive.
#[cfg(unix)]
pub fn take_foreground() {
    allow_tcsetpgrp();
    unsafe {
        libc::tcsetpgrp(0, libc::getpgrp());
    }
}

/// Hand the terminal to `pid`, which must lead its own process group.
#[cfg(unix)]
pub fn give_foreground(pid: u32) {
    allow_tcsetpgrp();
    unsafe {
        libc::tcsetpgrp(0, pid as i32);
    }
}

/// Whether this process's group is the terminal's foreground group. `None` when there is no
/// terminal, where the question does not apply. No production caller yet — the tests assert
/// with it that a foreground-taking child leaves the terminal where it found it.
#[cfg(unix)]
#[allow(dead_code)]
pub fn is_foreground() -> Option<bool> {
    unsafe {
        let fg = libc::tcgetpgrp(0);
        if fg == -1 {
            return None;
        }
        Some(fg == libc::getpgrp())
    }
}

/// Run a full-screen child: its own process group, the terminal for as long as it runs, the
/// terminal back afterwards. A child that stops itself (Ctrl+Z) is terminated and reported as a
/// plain success, so the caller keeps whatever it had rather than waiting on a stopped process.
///
/// The group here is deliberately *not* a new session, unlike the bash tool's children
/// (`tango_core::shell::detach_from_terminal`): `tcsetpgrp` only accepts a process group that is in
/// the terminal's session, so an editor in a fresh session could never be given the foreground.
/// This child must share the session, and gets its own group so a Ctrl+Z in the editor does not
/// stop Tango with it.
#[cfg(unix)]
pub fn run_with_terminal(command: &mut Command) -> io::Result<ExitStatus> {
    use std::os::unix::process::CommandExt;
    use std::os::unix::process::ExitStatusExt;
    command.process_group(0);
    let mut child = command.spawn()?;
    let pid = child.id();
    give_foreground(pid);
    let mut status = 0;
    let mut stopped = false;
    loop {
        let r = unsafe { libc::waitpid(pid as i32, &mut status, libc::WUNTRACED) };
        if r == pid as i32 {
            break;
        }
        if r == -1 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // The child is unreachable through waitpid (already reaped elsewhere, or not ours):
            // fall back to the handle so the caller still gets an answer.
            take_foreground();
            return child.wait();
        }
    }
    if libc::WIFSTOPPED(status) {
        stopped = true;
        // Continue first so the child can act on the termination, then make sure it is gone
        // before the terminal is handed back.
        unsafe {
            libc::kill(pid as i32, libc::SIGCONT);
            libc::kill(pid as i32, libc::SIGTERM);
        }
        loop {
            let r = unsafe { libc::waitpid(pid as i32, &mut status, 0) };
            if r == pid as i32
                || (r == -1 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
            {
                break;
            }
        }
    }
    take_foreground();
    Ok(if stopped {
        ExitStatus::from_raw(0)
    } else {
        ExitStatus::from_raw(status)
    })
}

#[cfg(not(unix))]
pub fn run_with_terminal(command: &mut Command) -> io::Result<ExitStatus> {
    command.status()
}

#[cfg(not(unix))]
pub fn take_foreground() {}

#[cfg(not(unix))]
pub fn give_foreground(_pid: u32) {}

#[cfg(not(unix))]
#[allow(dead_code)]
pub fn is_foreground() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a terminal the whole module has to be inert: the test harness, a pipe, a file.
    #[test]
    fn a_process_without_a_terminal_is_untouched() {
        if is_foreground().is_none() {
            take_foreground();
            give_foreground(std::process::id());
            assert_eq!(is_foreground(), None, "still no terminal, still no opinion");
        }
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.arg("-c").arg(script);
        c
    }

    /// The ordinary path: the child runs to completion and its status comes back unchanged.
    #[cfg(unix)]
    #[test]
    fn a_child_that_exits_normally_reports_its_status() {
        let ok = run_with_terminal(&mut shell("exit 0")).unwrap();
        assert!(ok.success(), "{ok:?}");
        let bad = run_with_terminal(&mut shell("exit 3")).unwrap();
        assert_eq!(bad.code(), Some(3), "{bad:?}");
    }

    /// A child that stops itself must not strand the caller: it is terminated and reported as
    /// success, and the child is gone by the time this returns.
    #[cfg(unix)]
    #[test]
    fn a_stopped_child_is_terminated_and_read_as_success() {
        let status = run_with_terminal(&mut shell("kill -STOP $$; sleep 30")).unwrap();
        assert!(
            status.success(),
            "a stopped editor is a backed-out edit: {status:?}"
        );
        // nothing is left stopped or running: the pid was reaped above, and the group is ours
        assert!(
            is_foreground().is_none() || is_foreground() == Some(true),
            "{:?}",
            is_foreground()
        );
    }

    /// The child gets its own process group, so a Ctrl+Z aimed at it cannot reach this process.
    #[cfg(unix)]
    #[test]
    fn the_child_leads_its_own_group() {
        let mine = unsafe { libc::getpgrp() };
        let mut c = shell(&format!(
            "test \"$(ps -o pgid= -p $$ | tr -d ' ')\" != {mine}"
        ));
        let status = run_with_terminal(&mut c).unwrap();
        assert!(
            status.success(),
            "the child's group must differ from ours: {status:?}"
        );
    }
}
