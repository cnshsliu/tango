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

/// A folder picked in the system's own dialog, to start a session in: launched from the
/// desktop the window has no shell to inherit a working directory from, and a session rooted
/// at `$HOME` lists the home directory when the user meant their project. Each platform uses
/// what it has: macOS `osascript`, Windows a PowerShell folder dialog, Linux `zenity` or
/// `kdialog` when either is installed. `None` when cancelled or unavailable.
#[tauri::command]
fn choose_folder() -> Option<String> {
    let picked = |out: std::process::Output| -> Option<String> {
        if !out.status.success() {
            return None; // cancelled, or nothing to show a dialog with
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // the AppleScript form ends with a slash; a session cwd should not carry one
        Some(path.trim_end_matches(['/', '\\']).to_string()).filter(|p| !p.is_empty())
    };
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Open a folder in Tango\")",
            ])
            .output()
            .ok()?;
        return picked(out);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let script = "\
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object System.Windows.Forms.FolderBrowserDialog
$f.Description = 'Open a folder in Tango'
$f.UseDescriptionForTitle = $true
if ($f.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::Out.WriteLine($f.SelectedPath) }";
        let out = std::process::Command::new("powershell.exe")
            // CREATE_NO_WINDOW: no console flashes behind the dialog
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
        return picked(out);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut zenity = std::process::Command::new("zenity");
        zenity.args(["--file-selection", "--directory", "--title=Open a folder in Tango"]);
        let mut kdialog = std::process::Command::new("kdialog");
        kdialog.args(["--title", "Open a folder in Tango", "--getexistingdirectory", "."]);
        for mut cmd in [zenity, kdialog] {
            match cmd.output() {
                Ok(out) => return picked(out),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            }
        }
        return None;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    {
        None
    }
}

/// Is there a release newer than this window? Asked once a day, off the window's thread:
/// the answer is the update card's (`version`, `notesUrl`, `downloadUrl`), or null when this
/// is the latest, the network is down, or `TANGO_NO_UPDATE_CHECK` is set. Never an error the
/// person has to see.
#[tauri::command]
async fn check_update() -> Value {
    tauri::async_runtime::spawn_blocking(|| {
        tango_desktop::check_update(
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
        )
    })
    .await
    .ok()
    .flatten()
    .map(|u| {
        serde_json::json!({
            "version": u.version,
            "notesUrl": u.notes_url,
            "downloadUrl": u.download_url,
        })
    })
    .unwrap_or_else(|| serde_json::Value::Null)
}

/// URL of the local Swarm command-center dashboard for the embedded view, if configured.
#[tauri::command]
fn swarm_dashboard_url() -> Option<String> {
    tango_desktop::swarm_dashboard_url()
}

/// Open a release page or package download in the system's browser. Only this repository's
/// URLs (see [`tango_desktop::is_release_url`]).
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !tango_desktop::is_release_url(&url) {
        return Err(format!("not a release URL: {url}"));
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(&url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        // `start "" <url>`: the empty title is what keeps a quoted URL from being taken for it
        c.args(["/c", "start", "", &url]).creation_flags(0x0800_0000);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&url);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    let mut cmd = {
        let _ = &url;
        std::process::Command::new("true")
    };
    let _ = &mut cmd;
    cmd.status()
        .map_err(|e| format!("cannot open the browser: {e}"))
        .and_then(|s| if s.success() { Ok(()) } else { Err("the browser did not open".into()) })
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

/// One line to stderr and to the shell's log file (`tango-desktop.log`; where that is on
/// each platform is [`tango_desktop::log_dir`]): launched from the desktop an app has no
/// terminal, and a window that stays dead with nothing written down is undebuggable.
fn diag(line: &str) {
    eprintln!("tango desktop: {line}");
    use std::io::Write;
    let Some(dir) = tango_desktop::log_dir() else {
        return;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("tango desktop: cannot make {}: {e}", dir.display());
        return;
    }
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
            // launched from the desktop (Finder, Explorer, the app grid) the working
            // directory is `/` or a system or install folder; a session rooted there would
            // see no project at all, so the window opens in the home directory
            let from_desktop = match std::env::current_dir() {
                Ok(cwd) => {
                    let exe_dir = std::env::current_exe()
                        .ok()
                        .and_then(|e| e.parent().map(std::path::Path::to_path_buf));
                    let system = std::env::var_os("WINDIR").map(std::path::PathBuf::from);
                    tango_desktop::cwd_is_desktop_launch(
                        &cwd,
                        exe_dir.as_deref().unwrap_or(std::path::Path::new("")),
                        system.as_deref(),
                    )
                }
                Err(_) => true,
            };
            if from_desktop {
                if let Some(home) = tango_desktop::home_dir() {
                    let _ = std::env::set_current_dir(home);
                }
            }
            let backend = Backend::new(Arc::new(Window(app.handle().clone())));
            app.manage(backend);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![start, send, shutdown, restart, markers, brief, save_image, ui_error, tango_bin, choose_folder, check_update, open_url, swarm_dashboard_url])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // the session ends with the window: serve runs its SessionEnd hooks
                window.state::<Backend>().shutdown();
            }
        })
        .run(tauri::generate_context!())
        .expect("tango desktop: cannot start the window");
}
