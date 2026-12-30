#[macro_use]
mod lang;

mod app;
mod child;
mod clipboard;
mod dialog;
mod keys;
mod launch;
mod nvim;
mod status;
mod swarm_summary;
mod termbg;
mod theme;
mod tty;
mod viewer;

use app::{App, RestartRequest};
use child::{Event, Serve};
use crossterm::{
    event::{self, Event as CEvent},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::layout::Rect;
use ratatui::{Terminal, backend::CrosstermBackend};
use std::error::Error;
use std::io::Stdout;
use std::sync::mpsc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

/// One frame inside DEC 2026 synchronized output (`CSI ?2026h … ?2026l`): the
/// terminal holds the old screen until the whole frame has arrived and swaps it
/// in at once, so streaming/animation redraws never show half-painted rows.
/// Terminals without 2026 ignore both sequences.
fn draw_synced<W: std::io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    app: &mut App,
) -> std::io::Result<()> {
    use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
    crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let drawn = terminal.draw(|f| app.draw(f)).map(|_| ());
    // always close the update, even if drawing failed, or the screen freezes
    execute!(terminal.backend_mut(), EndSynchronizedUpdate)?;
    drawn
}

/// Write an OSC 7501 report when the status changed. Best effort: a failed write only
/// means the terminal keeps the previous state until the next change.
fn report<W: std::io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    reporter: &mut status::Reporter,
    now: status::ProgramStatus,
) {
    use std::io::Write;
    if let Some(seq) = reporter.update(now) {
        let out = terminal.backend_mut();
        let _ = out.write_all(seq.as_bytes()).and_then(|_| out.flush());
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    entry();
    // A previous run may have left this terminal's foreground group pointing at a dead editor;
    // take it before the first read, or the first keystroke stops us (SIGTTIN).
    tty::take_foreground();
    enable_raw_mode()?;
    // before the input thread exists: the replies are read straight off stdin
    let probe = termbg::detect_once(Duration::from_millis(300));
    let kitty = probe.kitty_keys && std::env::var("TANGO_KITTY_KEYS").as_deref() != Ok("off");
    let mut stdout = std::io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        crossterm::cursor::Hide,
        crossterm::event::EnableMouseCapture,
        crossterm::event::EnableBracketedPaste
    )?;
    kitty_keys(&mut stdout, kitty, true)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let result = run(&mut terminal, kitty);

    // drop tango's status record so the pane doesn't keep claiming an agent at rest
    report(
        &mut terminal,
        &mut status::Reporter::default(),
        status::ProgramStatus::Clear,
    );
    kitty_keys(terminal.backend_mut(), kitty, false)?;
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        crossterm::event::DisableBracketedPaste,
        crossterm::event::DisableMouseCapture,
        crossterm::cursor::Show,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    match result {
        Err(e) => {
            eprintln!("tango-tui: {e}");
            std::process::exit(1);
        }
        Ok(Exit::Restart { request, language, model }) => restart(&request, &language, &model),
        Ok(Exit::Quit(Some(note))) => {
            println!("{note}");
        }
        Ok(Exit::Quit(None)) => {}
    }
    Ok(())
}

/// Kitty keyboard protocol, disambiguate level only: Shift+Enter, Ctrl+I vs
/// Tab and a bare Esc arrive as distinct keys; plain typing is unchanged. Pushed
/// on the terminal's flag stack, so popping restores whatever the shell had.
fn kitty_keys<W: std::io::Write>(out: &mut W, enabled: bool, on: bool) -> std::io::Result<()> {
    use crossterm::event::{
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    };
    // a terminal backend that cannot take the protocol (the legacy Windows console) is not an
    // error: it simply goes without, like every terminal that did not answer the query
    let unsupported = |e: &std::io::Error| e.kind() == std::io::ErrorKind::Unsupported;
    match (enabled, on) {
        (false, _) => Ok(()),
        (true, true) => execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .or_else(|e| if unsupported(&e) { Ok(()) } else { Err(e) }),
        (true, false) => execute!(out, PopKeyboardEnhancementFlags).or_else(|e| if unsupported(&e) { Ok(()) } else { Err(e) }),
    }
}

enum Exit {
    Quit(Option<String>),
    /// /restart: what the fresh process starts with (see `app::RestartRequest`), the interface
    /// language and — for a fresh session — the model in use
    Restart {
        request: RestartRequest,
        language: String,
        model: String,
    },
}

/// `tango` on PATH is this binary: interactive launches fall through to the TUI,
/// everything else runs the native CLI (one-shot, task, doctor, serve) in this process.
fn entry() {
    use std::io::IsTerminal;
    let raw: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // `tango acp`: the Agent Client Protocol face. It owns stdin/stdout as the only transport
    // (no terminal, no alternate screen), so it leaves before launch or the TUI is touched.
    if raw.first().is_some_and(|a| a == "acp") {
        std::process::exit(tango_acp::serve_stdio());
    }
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let utf8: Option<Vec<String>> = raw.iter().map(|a| a.to_str().map(String::from)).collect();
    match utf8.clone().and_then(|args| launch::parse(&args, tty)) {
        Some(opts) => {
            if let Err(e) = launch::apply(&opts) {
                eprintln!("\x1b[31m{e}\x1b[0m");
                std::process::exit(1);
            }
        }
        None => match utf8 {
            // the native core: the CLI (one-shot, task, doctor, serve) runs in here
            Some(args) => {
                static TUI: AtomicBool = AtomicBool::new(false);
                let code = tango_core::cli::run(args, Some(&|a: &tango_core::cli::Args| {
                    let o = launch::Opts {
                        yes: a.yes,
                        readonly: a.readonly,
                        cont: a.cont,
                        resume: a.resume.clone(),
                        pick: a.pick,
                        model: a.model.clone(),
                        cwd: a.cwd.clone(),
                        language: a.language.clone(),
                    };
                    TUI.store(true, Ordering::SeqCst);
                    if let Err(e) = launch::apply(&o) {
                        TUI.store(false, Ordering::SeqCst);
                        eprintln!("\x1b[31m{e}\x1b[0m");
                        1
                    } else {
                        0
                    }
                }));
                if !TUI.load(Ordering::SeqCst) {
                    std::process::exit(code);
                }
            }
            None => {
                eprintln!("tango: arguments are not valid UTF-8");
                std::process::exit(1);
            }
        },
    }
}

/// What the fresh process is started with: `tui`, and the interface language in use, so that
/// `/language` made before the restart is still the language after it.
fn restart_args(language: &str) -> [String; 3] {
    ["tui".to_string(), "--language".to_string(), language.to_string()]
}

/// What the fresh process finds in its environment: `(variable, Some(value))` sets it,
/// `(variable, None)` removes what this process had. A session to resume: its id, and the model
/// comes back with it. `None` — a session nothing was said in, whose file the old serve deleted
/// as it closed: no id, no session picker (a launch with a bare `-r` must not open it again),
/// and the model in use, so the fresh TUI opens a new session with it. `plan` is `/plan on`:
/// kept like the permission mode, and removed when off so an older restart's value cannot stick.
fn restart_env(
    resume: Option<&str>,
    mode: &str,
    model: &str,
    plan: bool,
) -> Vec<(&'static str, Option<String>)> {
    let mut env = vec![
        ("TANGO_MODE", Some(mode.to_string())),
        ("TANGO_PLAN", plan.then(|| "1".to_string())),
    ];
    match resume {
        Some(session) => {
            env.push(("TANGO_RESUME", Some(session.to_string())));
            // a resumed session brings back its own model
            env.push(("TANGO_MODEL", None));
            // a bare `-r` launch left the picker flag behind; the resumed session needs none
            env.push(("TANGO_PICK_SESSION", None));
        }
        None => {
            env.push(("TANGO_RESUME", None));
            env.push(("TANGO_PICK_SESSION", None));
            env.push(("TANGO_MODEL", Some(model.to_string())));
        }
    }
    env
}

/// The `TANGO_BIN` value a fresh launch would set for this executable (quoted when the path
/// has spaces, the form `split_bin` reads): `/restart` refreshes it so the new TUI starts its
/// serve from the same binary it just re-exec'd, even when an installed path moved.
fn restart_bin(exe: &std::path::Path) -> String {
    let s = exe.to_string_lossy().into_owned();
    if s.contains(' ') { format!("\"{s}\"") } else { s }
}

/// Replace this process with a fresh copy of the TUI binary (picks up a rebuilt
/// executable, and so does the serve child it starts): resuming the same session, or —
/// when nothing was said in it yet — opening a new one with the model in use.
fn restart(request: &RestartRequest, language: &str, model: &str) {
    let session = request.resume.as_deref();
    let fail = |e: &dyn std::fmt::Display| {
        let back = match session {
            Some(session) => tr!("恢复：tango --resume {session}" | "To resume: tango --resume {session}"),
            None => tr!("重新启动：tango" | "To start it again: tango"),
        };
        eprintln!("tango-tui: restart failed: {e}\n{back}");
        std::process::exit(1);
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.env("TANGO_BIN", restart_bin(&exe));
    // launch args were applied at startup (cwd, TANGO_* env); `tui` keeps the
    // fresh copy in the TUI and the env below picks the session, the model and the mode
    cmd.args(restart_args(language));
    for (key, value) in restart_env(session, &request.mode, model, request.plan) {
        match value {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec(); // only returns on failure
        fail(&e);
    }
    #[cfg(not(unix))]
    match cmd.status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => fail(&e),
    }
}

/// Share one paint across queued stream deltas and pointer motion, preserving
/// FIFO order. Never wait for a batch to fill. Press, release, keyboard and
/// other state transitions end the batch before processing later events.
fn drain_frame(
    rx: &mpsc::Receiver<Event>,
    mut handle: impl FnMut(Event) -> Result<bool, Box<dyn Error>>,
) -> Result<bool, Box<dyn Error>> {
    let mut ev = rx.recv()?;
    let started = std::time::Instant::now();
    let mut count = 0;
    loop {
        use crossterm::event::{MouseEvent, MouseEventKind};
        count += 1;
        let batchable = matches!(
            &ev,
            Event::Server(_, tango_client::frame::Frame::Stream(_))
                | Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(_) | MouseEventKind::Moved,
                    ..
                })
        );
        if handle(ev)? {
            return Ok(true);
        }
        if !batchable || count == 256 || started.elapsed() >= Duration::from_millis(4) {
            return Ok(false);
        }
        let Ok(next) = rx.try_recv() else { return Ok(false) };
        ev = next;
    }
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    kitty: bool,
) -> Result<Exit, Box<dyn Error>> {
    let (tx, rx) = mpsc::channel::<Event>();
    let mut serve = Serve::spawn(tx.clone(), 0, None, None, None)?;
    let input_enabled = Arc::new(AtomicBool::new(true));
    // while a turn runs, the heartbeat speeds up (~8fps) so the thinking bar's
    // color wave can scroll; idle stays at the cheap 1s heartbeat
    let animating = Arc::new(AtomicBool::new(false));

    // crossterm has no pollable fd we own: a thread forwards terminal input into the same queue
    thread::spawn({
        let tx = tx.clone();
        let input_enabled = input_enabled.clone();
        let animating = animating.clone();
        move || {
            let mut last_tick = std::time::Instant::now();
            loop {
                // heartbeat: 1s while idle (timers and rotating tips), or ~120ms
                // while animating (the thinking bar's scrolling color wave)
                let beat = if animating.load(Ordering::Relaxed) {
                    Duration::from_millis(120)
                } else {
                    Duration::from_secs(1)
                };
                if last_tick.elapsed() >= beat {
                    last_tick = std::time::Instant::now();
                    let _ = tx.send(Event::Tick);
                }
                if !input_enabled.load(Ordering::Relaxed) {
                    thread::sleep(beat.min(Duration::from_millis(50)));
                    continue;
                }
                match event::poll(beat.min(Duration::from_millis(200))) {
                    Ok(true) => match event::read() {
                        Ok(CEvent::Key(k)) => {
                            if tx.send(Event::Key(k)).is_err() {
                                return;
                            }
                        }
                        Ok(CEvent::Mouse(m)) => {
                            if tx.send(Event::Mouse(m)).is_err() {
                                return;
                            }
                        }
                        Ok(CEvent::Resize(w, h)) => {
                            if tx.send(Event::Resized(w, h)).is_err() {
                                return;
                            }
                        }
                        Ok(CEvent::Paste(s)) => {
                            if tx.send(Event::Paste(s)).is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => return,
                    },
                    Ok(false) => {}
                    Err(_) => return, // terminal gone; the main loop will notice via draw
                }
            }
        }
    });

    let mut app = App::new();
    // `--language` (launch put it in the environment): this run's language, over the setting
    if let Some(language) = std::env::var("TANGO_LANGUAGE")
        .ok()
        .and_then(|v| lang::parse_language(&v))
    {
        app.language_pinned = true;
        app.language = language;
        lang::set(language.resolve());
    }
    animating.store(app.wants_animation(), Ordering::Relaxed);
    let mut reporter = status::Reporter::default();
    loop {
        draw_synced(terminal, &mut app)?;
        report(terminal, &mut reporter, app.program_status());
        if drain_frame(&rx, |ev| {
            match ev {
                // Drop late frames from a replaced serve child, even within a burst.
                Event::Server(epoch, _) | Event::Gone(epoch) if epoch != serve.epoch => Ok(false),
                Event::Resized(w, h) => {
                    terminal.resize(Rect::new(0, 0, w, h))?;
                    Ok(app.handle(Event::Resized(w, h), &mut serve))
                }
                ev => Ok(app.handle(ev, &mut serve) || app.quit),
            }
        })? {
            break;
        }
        animating.store(app.wants_animation(), Ordering::Relaxed);
        if let Some(enabled) = app.mouse_capture.take() {
            if enabled {
                execute!(terminal.backend_mut(), crossterm::event::EnableMouseCapture)?;
            } else {
                execute!(
                    terminal.backend_mut(),
                    crossterm::event::DisableMouseCapture
                )?;
            }
        }
        if let Some(request) = app.nvim_request.take() {
            // Neovim owns the tty: no mail note may be typed into it
            report(terminal, &mut reporter, status::ProgramStatus::Clear);
            input_enabled.store(false, Ordering::Relaxed);
            // let the input thread finish its current poll before Neovim takes the tty
            thread::sleep(Duration::from_millis(220));
            kitty_keys(terminal.backend_mut(), kitty, false)?; // Neovim negotiates its own
            disable_raw_mode()?;
            execute!(
                terminal.backend_mut(),
                crossterm::event::DisableBracketedPaste,
                crossterm::event::DisableMouseCapture,
                crossterm::cursor::Show,
                LeaveAlternateScreen
            )?;
            let result = if request.plain {
                crate::nvim::run_plain(&request.editor.executable, &request.viewer.text)
            } else {
                crate::nvim::run(&request.editor, &request.viewer.text, request.read_only)
            };
            // The editor took the foreground; without taking it back the next read of stdin
            // raises SIGTTIN and this whole session stops with no key pressed.
            tty::take_foreground();
            enable_raw_mode()?;
            execute!(
                terminal.backend_mut(),
                EnterAlternateScreen,
                crossterm::cursor::Hide,
                crossterm::event::EnableBracketedPaste
            )?;
            kitty_keys(terminal.backend_mut(), kitty, true)?;
            if app.mouse_enabled() {
                execute!(terminal.backend_mut(), crossterm::event::EnableMouseCapture)?;
            }
            terminal.clear()?;
            input_enabled.store(true, Ordering::Relaxed);
            match result {
                Ok(text) => match request.target {
                    nvim::NvimTarget::Draft => app.finish_draft_nvim(&request.viewer.text, text),
                    nvim::NvimTarget::Viewer => {
                        app.finish_nvim(request.viewer, text, request.read_only)
                    }
                },
                Err(error) => match request.target {
                    nvim::NvimTarget::Draft => {
                        app.nvim_draft_error(&request.viewer.text, error.to_string())
                    }
                    nvim::NvimTarget::Viewer => app.nvim_error(request.viewer, error.to_string()),
                },
            }
        }
        // the app asked for another session (/resume) or a fresh one (/new): respawn serve
        if let Some(target) = app.respawn.take() {
            let mode = app.mode().to_string();
            let model = if target.is_none() {
                Some(app.model().to_string())
            } else {
                None
            };
            // the old session ends here: let its SessionEnd hooks run before the new one starts
            serve.shutdown(if target.is_none() { "new" } else { "resume" });
            let next = Serve::spawn(
                tx.clone(),
                serve.epoch + 1,
                target.as_deref(),
                Some(&mode),
                model.as_deref(),
            )?;
            let _old = std::mem::replace(&mut serve, next); // drop kills the previous child
        }
    }
    if let Some(e) = app.err {
        Err(e.into())
    } else if let Some(request) = app.restart.take() {
        serve.shutdown("restart");
        drop(serve); // kill + reap the old serve so its session lock is free for the new one
        Ok(Exit::Restart {
            request,
            language: app.language.name().to_string(),
            model: app.model().to_string(),
        })
    } else {
        serve.shutdown_with("exit", app.discard_on_exit);
        // hand the user the way back before the process goes away
        Ok(Exit::Quit(app.exit_note()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[test]
    fn restart_of_an_empty_session_opens_a_new_one_and_of_a_used_one_resumes_it() {
        // nothing was said in the session: its file is gone by the time the fresh TUI runs
        let fresh = restart_env(None, "ask", "zhipu-plan/glm-5.4", false);
        assert!(fresh.contains(&("TANGO_RESUME", None)), "{fresh:?}");
        assert!(fresh.contains(&("TANGO_PICK_SESSION", None)), "no picker from an old bare -r launch");
        assert!(fresh.contains(&("TANGO_MODEL", Some("zhipu-plan/glm-5.4".to_string()))), "the model in use carries over");
        assert!(fresh.contains(&("TANGO_MODE", Some("ask".to_string()))));
        assert!(fresh.contains(&("TANGO_PLAN", None)), "plan off: no value carried");
        // something was said: resumed by id, the model comes back with the session
        let resumed = restart_env(Some("a1b2c3d4e5f67890"), "auto", "zhipu-plan/glm-5.4", true);
        assert!(resumed.contains(&("TANGO_RESUME", Some("a1b2c3d4e5f67890".to_string()))));
        assert!(resumed.contains(&("TANGO_MODEL", None)));
        assert!(resumed.contains(&("TANGO_MODE", Some("auto".to_string()))));
        assert!(resumed.contains(&("TANGO_PLAN", Some("1".to_string()))), "/plan on survives the restart");
        assert!(resumed.contains(&("TANGO_PICK_SESSION", None)), "a resumed session never opens the picker");
        let req = RestartRequest { resume: None, mode: "ask".into(), plan: false };
        assert!(req.resume.is_none());
    }

    #[test]
    fn restart_refreshes_the_serve_binary_to_this_executable() {
        let exe = std::path::Path::new("/opt/tango/bin/tango-tui");
        assert_eq!(restart_bin(exe), "/opt/tango/bin/tango-tui");
        let spaced = std::path::Path::new("/Users/a b/Applications/Tango App/tango-tui");
        assert_eq!(restart_bin(spaced), "\"/Users/a b/Applications/Tango App/tango-tui\"");
    }

    #[test]
    fn restart_passes_the_interface_language_along() {
        let a = restart_args("zh");
        assert_eq!(a[0], "tui");
        assert_eq!(&a[1..], ["--language", "zh"]);
        assert_eq!(restart_args("auto")[2], "auto");
    }

    #[test]
    fn kitty_keys_push_disambiguate_and_pop_only_when_supported() {
        let mut out = Vec::new();
        kitty_keys(&mut out, true, true).unwrap();
        kitty_keys(&mut out, true, false).unwrap();
        // without a VT console (the test harness on Windows) the legacy backend cannot write
        // the sequences: that is the "goes without" case, not a failure
        if cfg!(windows) && out.is_empty() {
            return;
        }
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[>1u\x1b[<1u");
        let mut none = Vec::new();
        kitty_keys(&mut none, false, true).unwrap();
        kitty_keys(&mut none, false, false).unwrap();
        assert!(none.is_empty(), "terminals without the protocol get nothing");
    }

    #[test]
    fn stream_burst_reaches_key_before_repainting_and_preserves_order() {
        let (tx, rx) = mpsc::channel();
        let delta = || Event::Server(1, serde_json::json!({
            "type":"stream", "event":{"type":"text","delta":"x"}
        }).into());
        for _ in 0..200 { tx.send(delta()).unwrap(); }
        tx.send(Event::Key(crossterm::event::KeyCode::Char('中').into())).unwrap();
        tx.send(delta()).unwrap();
        tx.send(Event::Server(1, tango_client::frame::Frame::Message)).unwrap();
        let mut seen = 0;
        let mut key_at = None;
        drain_frame(&rx, |ev| {
            match ev {
                Event::Server(_, _) => seen += 1,
                Event::Key(_) => key_at = Some(seen),
                _ => unreachable!(),
            }
            Ok(false)
        }).unwrap();
        assert_eq!(key_at, Some(200));
        assert!(matches!(rx.try_recv(), Ok(Event::Server(_, tango_client::frame::Frame::Stream(_)))));
        assert!(matches!(rx.try_recv(), Ok(Event::Server(_, tango_client::frame::Frame::Message))));
    }

    #[test]
    fn drag_burst_does_not_queue_a_redraw_per_column() {
        use crossterm::event::{MouseButton::Left, MouseEvent, MouseEventKind::*};
        let (tx, rx) = mpsc::channel();
        let mouse = |kind, column| Event::Mouse(MouseEvent {
            kind, column, row: 5, modifiers: crossterm::event::KeyModifiers::NONE,
        });
        tx.send(mouse(Down(Left), 1)).unwrap();
        for x in 2..100 { tx.send(mouse(Drag(Left), x)).unwrap(); }
        tx.send(mouse(Up(Left), 99)).unwrap();
        tx.send(Event::Tick).unwrap();
        let mut seen = Vec::new();
        for _ in 0..2 {
            drain_frame(&rx, |ev| {
                if let Event::Mouse(m) = ev { seen.push((m.kind, m.column)); }
                Ok(false)
            }).unwrap();
        }
        assert_eq!(seen.first(), Some(&(Down(Left), 1)));
        assert_eq!(seen.last(), Some(&(Up(Left), 99)));
        assert_eq!(seen[seen.len()-2], (Drag(Left), 99));
        assert!(matches!(rx.try_recv(), Ok(Event::Tick)));
    }

    #[test]
    fn every_frame_is_wrapped_in_synchronized_output() {
        let buf = Shared::default();
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 40, 10)),
        };
        let mut terminal =
            Terminal::with_options(CrosstermBackend::new(buf.clone()), options).unwrap();
        let mut app = App::new();
        draw_synced(&mut terminal, &mut app).unwrap();
        let out = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
        let begin = out.find("\x1b[?2026h").expect("begin sync");
        let end = out.rfind("\x1b[?2026l").expect("end sync");
        assert_eq!(begin, 0, "nothing painted before the update opens");
        assert!(out[begin..end].len() > 20, "the frame's cells are inside");
        assert_eq!(end + "\x1b[?2026l".len(), out.len(), "update closes last");
    }
}
