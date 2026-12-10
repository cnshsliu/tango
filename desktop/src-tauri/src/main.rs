//! The window: a thin shell over [`tango_desktop::Backend`]. Commands are the backend's methods;
//! every serve frame goes out as the `frame` event, and the page is the only renderer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde_json::Value;
use std::sync::Arc;
use tauri::{Emitter, Manager, State};
use tango_desktop::{Backend, StartArgs};

/// What the page gets: `frame` (a serve frame, `_epoch` stamped), `log` (serve's stderr) and
/// `gone` (the child exited).
struct Window(tauri::AppHandle);

impl tango_desktop::Emit for Window {
    fn emit(&self, event: &str, payload: Value) {
        let _ = self.0.emit(event, payload);
    }
}

#[tauri::command]
fn start(backend: State<Backend>, cwd: Option<String>, resume: Option<String>) -> Result<(), String> {
    backend.start(StartArgs { cwd, resume })
}

/// A folder picked in the system's own dialog, to start a session in: from Finder the window
/// has no shell to inherit a working directory from, and a session rooted at `$HOME` lists the
/// home directory when the user meant their project. macOS gets the real dialog; elsewhere a
/// path can still be passed to `start` directly (the picker is a mac convenience today).
#[tauri::command]
fn choose_folder() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Open a folder in Tango\")",
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None; // cancelled
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // the AppleScript form ends with a slash; a session cwd should not
        return Some(path.trim_end_matches('/').to_string()).filter(|p| !p.is_empty());
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[tauri::command]
fn send(backend: State<Backend>, line: String) -> Result<(), String> {
    backend.send(&line)
}

#[tauri::command]
fn shutdown(backend: State<Backend>) {
    backend.shutdown();
}

#[tauri::command]
fn restart(backend: State<Backend>) -> Result<(), String> {
    backend.restart()
}

/// A message's `?choice` / `?todos` / `?suggest` / `?done`, read by tango's own grammar.
#[tauri::command]
fn markers(text: String) -> Value {
    tango_desktop::markers(&text)
}

/// A tool call's one-line summary, from its arguments.
#[tauri::command]
fn brief(input: Value) -> Value {
    tango_desktop::brief(&input)
}

/// Write an image the window pasted or picked; returns the path a prompt carries.
#[tauri::command]
fn save_image(data: String, mime: String) -> Result<String, String> {
    tango_desktop::save_image(&data, &mime)
}

/// A page error, reported to the shell that launched the window: a broken page is a log line,
/// not a blank window.
#[tauri::command]
fn ui_error(message: String) {
    diag(&format!("ui: {message}"));
}

/// One line to stderr and to `~/Library/Logs/tango-desktop.log`: launched from Finder an app
/// has no terminal, and a window that stays dead with nothing written down is undebuggable.
fn diag(line: &str) {
    eprintln!("tango desktop: {line}");
    use std::io::Write;
    if let Some(home) = std::env::var_os("HOME") {
        let dir = std::path::Path::new(&home).join("Library/Logs");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("tango-desktop.log"))
        {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{secs} {line}");
        }
    }
}

/// Where serve lives: `TANGO_BIN`, else the sidecar that sits next to this executable in a
/// bundle, else `tango` on PATH.
#[tauri::command]
fn tango_bin() -> String {
    tango_client::default_bin().to_string_lossy().into_owned()
}

/// The packaged app's own `tango`, when there is one next to the executable
/// (`Tango.app/Contents/MacOS/tango`): the bundle runs its session on the binary it ships,
/// never on whatever `tango` happens to be in the user's PATH.
fn sidecar() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) { "tango.exe" } else { "tango" };
    let path = dir.join(name);
    path.is_file().then_some(path)
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let exe = std::env::current_exe().map(|e| e.display().to_string()).unwrap_or_default();
            // In a bundle the window runs the binary it ships, whatever the launching shell
            // had set: a `TANGO_BIN` or a `TANGO_RESUME` reaching the app from the tango
            // terminal it was `open`ed from pointed it at another binary and another session
            // (one another serve holds), and the window came up dead. `TANGO_BIN` is for the
            // unbundled `cargo run`, where there is no sidecar to prefer.
            if let Some(sidecar) = sidecar() {
                unsafe { std::env::set_var("TANGO_BIN", sidecar) };
                // the serve's own inputs belong to the session it opens, not to the shell
                for key in ["TANGO_RESUME", "TANGO_MODEL", "TANGO_PICK_SESSION", "TANGO_TUI", "TANGO_LAUNCH_NOTICE"] {
                    unsafe { std::env::remove_var(key) };
                }
            }
            diag(&format!(
                "started: exe={exe} bin={} cwd={} sidecar={}",
                tango_client::default_bin().display(),
                std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
                sidecar().is_some()
            ));
            // launched from Finder the working directory is `/`; a session rooted there would
            // see no project at all
            let at_root = std::env::current_dir()
                .map(|d| d == std::path::Path::new("/"))
                .unwrap_or(false);
            if at_root {
                if let Some(home) = std::env::var_os("HOME") {
                    let _ = std::env::set_current_dir(home);
                }
            }
            let backend = Backend::new(Arc::new(Window(app.handle().clone())));
            app.manage(backend);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![start, send, shutdown, restart, markers, brief, save_image, ui_error, tango_bin, choose_folder])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // the session ends with the window: serve runs its SessionEnd hooks
                window.state::<Backend>().shutdown();
            }
        })
        .run(tauri::generate_context!())
        .expect("tango desktop: cannot start the window");
}
