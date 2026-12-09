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
    eprintln!("tango desktop ui: {message}");
}

/// Where serve lives: `TANGO_BIN` when a packaged app points at its sidecar, else `tango` on PATH.
#[tauri::command]
fn tango_bin() -> String {
    tango_client::default_bin().to_string_lossy().into_owned()
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let backend = Backend::new(Arc::new(Window(app.handle().clone())));
            app.manage(backend);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![start, send, shutdown, restart, markers, brief, save_image, ui_error, tango_bin])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // the session ends with the window: serve runs its SessionEnd hooks
                window.state::<Backend>().shutdown();
            }
        })
        .run(tauri::generate_context!())
        .expect("tango desktop: cannot start the window");
}
