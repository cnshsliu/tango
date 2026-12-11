//! The desktop shell's backend: one `tango serve` child, its frames as events, and the few
//! decisions the window asks Rust for.
//!
//! The window is only a renderer. Everything that is a judgement — what a `?choice` block asks,
//! what a tool line says, what the permission dialog offers — is answered here, by the same
//! `tango-core` functions the TUI and the ACP adapter use, so a feature added for one face is a
//! feature all of them share.
//!
//! [`Backend`] takes an [`Emit`] sink instead of a Tauri `AppHandle`, so the whole thing runs and
//! is tested without a window (`tests/desktop.rs` drives it against the real `tango serve`).
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tango_client::{Child, Line, Spec};
use serde_json::{json, Value};

/// Where a frame goes: the window in the app, a list in the tests.
pub trait Emit: Send + Sync + 'static {
    fn emit(&self, event: &str, payload: Value);
}

/// Nothing to tell (a backend built only to answer `markers`).
impl Emit for () {
    fn emit(&self, _event: &str, _payload: Value) {}
}

/// The serve child behind the window.
pub struct Backend {
    child: Mutex<Option<Child>>,
    emit: Arc<dyn Emit>,
    /// bumped on every spawn: a replaced child's late lines are dropped
    epoch: AtomicU64,
    /// what the last spawn was told, so `restart` can repeat it
    last: Mutex<StartArgs>,
}

/// How a session was opened; `None` fields mean "a new session here".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StartArgs {
    pub cwd: Option<String>,
    pub resume: Option<String>,
}

impl Backend {
    pub fn new(emit: Arc<dyn Emit>) -> Backend {
        Backend {
            child: Mutex::new(None),
            emit,
            epoch: AtomicU64::new(0),
            last: Mutex::new(StartArgs::default()),
        }
    }

    /// Start (or replace) the serve child. Frames arrive on the `frame` event; the first is
    /// `hello`, which carries the session id the window shows.
    pub fn start(&self, args: StartArgs) -> Result<(), String> {
        {
            let mut slot = self.child.lock().unwrap();
            if let Some(mut old) = slot.take() {
                old.shutdown("switch", Duration::from_millis(1500));
            }
        }
        *self.last.lock().unwrap() = args.clone();
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let (lines, rx) = channel::<Line>();
        let spec = Spec {
            bin: None,
            resume: args.resume.as_deref(),
            // a window has no terminal to ask in: like the TUI's respawn, the mode comes from
            // the session's own setting (serve reads config.json); nothing is forced here
            mode: None,
            model: None,
            cwd: args.cwd.as_deref().map(std::path::Path::new),
        };
        let child = Child::spawn(&spec, lines).map_err(|e| format!("cannot start tango serve: {e}"))?;
        *self.child.lock().unwrap() = Some(child);

        let emit = self.emit.clone();
        std::thread::spawn(move || {
            for line in rx {
                let current = epoch;
                match line {
                    Line::Out(text) => match serde_json::from_str::<Value>(&text) {
                        Ok(v) => {
                            // the frame's own epoch rides along: the window drops what a
                            // replaced child says after the switch
                            let mut v = v;
                            if let Some(o) = v.as_object_mut() {
                                o.insert("_epoch".into(), json!(current));
                            }
                            emit.emit("frame", v);
                        }
                        // stdout is protocol-only: a line that is not JSON is not a frame
                        Err(_) => {}
                    },
                    Line::Err(text) => emit.emit("log", json!({"line": text, "_epoch": current})),
                    Line::Gone => emit.emit("gone", json!({"_epoch": current})),
                }
            }
        });
        Ok(())
    }

    /// Send one serve command, as the window wrote it. The window owns the ids: it numbers its
    /// own requests and matches the `result` frames that come back.
    pub fn send(&self, line: &str) -> Result<(), String> {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
        if v.get("cmd").and_then(Value::as_str).is_none() {
            return Err("a command needs a cmd".into());
        }
        let mut slot = self.child.lock().unwrap();
        let child = slot.as_mut().ok_or("no session is open")?;
        child.notify(&v);
        Ok(())
    }

    /// Close the session (serve runs its SessionEnd hooks) and stop the child.
    pub fn shutdown(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            c.shutdown("window closed", Duration::from_millis(1500));
        }
    }

    /// Reopen the last session — the window's "reconnect" after a crash or a new binary.
    pub fn restart(&self) -> Result<(), String> {
        let args = self.last.lock().unwrap().clone();
        self.start(args)
    }

    /// The epoch of the running child, or 0 before the first start.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            c.shutdown("window closed", Duration::from_millis(1000));
        }
    }
}

/// What a message's protocol markers ask for, read by the rules the TUI and ACP use.
///
/// The window renders the answer; it never re-implements the grammar. `text` is the message with
/// the marker lines taken out, `choices` an open `?choice` block (labels and their notes),
/// `todos` the items a `?todos` block added, `suggests` the inline `?suggest` lines, and `done`
/// whether the model marked a to-do finished.
pub fn markers(text: &str) -> Value {
    let lines: Vec<&str> = text.trim_end().split('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut choices: Vec<Value> = Vec::new();
    let mut preview: Vec<String> = Vec::new();
    let mut todos: Vec<String> = Vec::new();
    let mut suggests: Vec<String> = Vec::new();
    let mut done = false;
    let mut in_choice = false;
    let mut in_fence = false;
    let mut skipped = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        // a fenced block is code: nothing inside it is a marker, and the closing fence is code
        // again rather than prose
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            kept.push(line);
            i += 1;
            continue;
        }
        if in_fence {
            kept.push(line);
            i += 1;
            continue;
        }
        if in_choice {
            let labels: Vec<&str> = choices.iter().filter_map(|c| c["label"].as_str()).collect();
            match tango_core::markers::choice_step(line, skipped, &labels) {
                tango_core::markers::Step::Option(label) => {
                    choices.push(json!({"label": label, "note": Value::Null}));
                    skipped = false;
                    i += 1;
                    continue;
                }
                tango_core::markers::Step::Skip => {
                    skipped = true;
                    i += 1;
                    continue;
                }
                tango_core::markers::Step::Preview(p) => {
                    preview.push(p.to_string());
                    i += 1;
                    continue;
                }
                tango_core::markers::Step::Note(note) => {
                    if let Some(last) = choices.last_mut() {
                        last["note"] = json!(note);
                    }
                    i += 1;
                    continue;
                }
                tango_core::markers::Step::Await => {
                    i += 1;
                    continue;
                }
                tango_core::markers::Step::Close => {
                    in_choice = false;
                    skipped = false;
                    // fall through: this line belongs to the message
                }
            }
        }
        if let Some(pos) = tango_core::markers::directive_pos(line, "?choice", true) {
            if !line[..pos].trim_end().is_empty() {
                kept.push(line[..pos].trim_end());
            }
            in_choice = true;
            i += 1;
            continue;
        }
        if let Some(pos) = tango_core::markers::directive_pos(line, "?done", true) {
            if !line[..pos].trim_end().is_empty() {
                kept.push(line[..pos].trim_end());
            }
            done = true;
            i += 1;
            continue;
        }
        if let Some(pos) = tango_core::markers::directive_pos(line, "?todos", true) {
            if !line[..pos].trim_end().is_empty() {
                kept.push(line[..pos].trim_end());
            }
            let first = line[pos + "?todos".len()..].trim();
            if !first.is_empty() {
                todos.push(first.to_string());
            }
            let (more, next) = tango_core::markers::todos_items(&lines, i);
            todos.extend(more.into_iter().map(String::from));
            i = next;
            continue;
        }
        if let Some(pos) = tango_core::markers::directive_pos(line, "?suggest", false) {
            if !line[..pos].trim_end().is_empty() {
                kept.push(line[..pos].trim_end());
            }
            let rest = line[pos + "?suggest".len()..].trim();
            if !rest.is_empty() {
                suggests.push(rest.to_string());
            }
            i += 1;
            continue;
        }
        kept.push(line);
        i += 1;
    }
    json!({
        "text": kept.join("\n"),
        "choices": choices,
        "preview": preview,
        "todos": todos,
        "suggests": suggests,
        "done": done,
    })
}

/// Write an image the window pasted or picked, so a prompt can carry it like the TUI's.
/// Returns the path; the file lives in the temp directory and is cleaned up by the OS.
pub fn save_image(data: &str, mime: &str) -> Result<String, String> {
    use base64_lite::decode;
    let bytes = decode(data).ok_or("the image is not base64")?;
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("tango-desktop-{stamp}.{ext}"));
    std::fs::write(&path, bytes).map_err(|e| format!("cannot write the image: {e}"))?;
    Ok(path.to_string_lossy().into_owned())
}

mod base64_lite {
    /// Standard base64, padding optional. Small on purpose: the workspace ships no base64 crate
    /// and an image is the only thing the window encodes.
    pub fn decode(s: &str) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(s.len() / 4 * 3);
        let mut buf = 0u32;
        let mut bits = 0u32;
        for c in s.bytes() {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => break,
                b'\n' | b'\r' | b' ' | b'\t' => continue,
                _ => return None,
            };
            buf = (buf << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buf >> bits) as u8);
            }
        }
        Some(out)
    }
}

/// A tool call's one-line summary (the ⚙ line's text) and whether it runs in the background.
pub fn brief(input: &Value) -> Value {
    let s = tango_core::tool_brief::call_summary(input);
    json!({"text": s.text, "background": s.background})
}

/// The person's home directory: `$HOME` (macOS, Linux), else `$USERPROFILE` (Windows).
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(Into::into)
}

/// The directory the shell's log file (`tango-desktop.log`) goes in. Launched from the
/// desktop an app has no terminal, so a window that stays dead leaves one line here:
/// macOS `~/Library/Logs`, Linux `$XDG_STATE_HOME/tango` (else `~/.local/state/tango`),
/// Windows `%LOCALAPPDATA%\Tango\logs` (else `<home>\Tango\logs`).
pub fn log_dir() -> Option<std::path::PathBuf> {
    let home = home_dir();
    #[cfg(target_os = "macos")]
    {
        home.map(|h| h.join("Library/Logs"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_os = "windows")]
        let base = std::env::var_os("LOCALAPPDATA").map(Into::into).or(home);
        #[cfg(not(target_os = "windows"))]
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(Into::into)
            .or_else(|| home.map(|h| h.join(".local/state")));
        base.map(|b| {
            if cfg!(windows) {
                b.join("Tango/logs")
            } else {
                b.join("tango")
            }
        })
    }
}

/// Whether a window that started in `current` should open its session in the home directory
/// instead. That is the desktop launch: from Finder the working directory is `/`, and from
/// Explorer or the Start menu it is where the app is installed or a system directory — none
/// of them is a project, and a session there lists the wrong tree. `exe_dir` is where this
/// executable lives; `system` the OS's own directory (`C:\Windows`), when there is one.
pub fn cwd_is_desktop_launch(
    current: &std::path::Path,
    exe_dir: &std::path::Path,
    system: Option<&std::path::Path>,
) -> bool {
    if current == std::path::Path::new("/") {
        return true;
    }
    if current == exe_dir {
        // the install directory itself (Explorer launches an app there). Only equality: a
        // `cargo run` from a checkout has its executable somewhere under the working
        // directory, and that is a project the person meant.
        return true;
    }
    system.is_some_and(|s| current.starts_with(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_without_markers_is_left_alone() {
        let m = markers("好的，改完了。\n\n- 一行\n- 两行");
        assert_eq!(m["text"], "好的，改完了。\n\n- 一行\n- 两行");
        assert_eq!(m["choices"], json!([]));
        assert_eq!(m["todos"], json!([]));
        assert_eq!(m["done"], false);
    }

    #[test]
    fn a_choice_block_becomes_options_with_notes_and_leaves_the_text() {
        let m = markers("要改吗？\n?choice\n1. 现在就改\n   会重启服务\n2. 待会儿\n\n就这样。");
        assert_eq!(m["text"], "要改吗？\n\n就这样。");
        assert_eq!(m["choices"][0]["label"], "现在就改");
        assert_eq!(m["choices"][0]["note"], "会重启服务");
        assert_eq!(m["choices"][1]["label"], "待会儿");
        assert_eq!(m["choices"][1]["note"], Value::Null);
    }

    #[test]
    fn todos_are_collected_and_done_is_reported() {
        let m = markers("先记下来。\n?todos\n- 修冷启动\n2. 补测试\n\n做完了。\n?done");
        assert_eq!(m["todos"], json!(["修冷启动", "补测试"]));
        assert_eq!(m["done"], true);
        assert_eq!(m["text"], "先记下来。\n\n做完了。");
    }

    #[test]
    fn suggests_keep_their_text_and_leave_the_message() {
        let m = markers("顺便 ?suggest 升级依赖");
        assert_eq!(m["suggests"], json!(["升级依赖"]));
        assert_eq!(m["text"], "顺便");
    }

    #[test]
    fn a_marker_inside_code_is_code() {
        let m = markers("```\n?todos\n- 不是待办\n```");
        assert_eq!(m["todos"], json!([]));
        assert!(m["text"].as_str().unwrap().contains("?todos"));
    }

    #[test]
    fn an_image_is_written_where_a_prompt_can_carry_it() {
        // "hi" in base64, the same string the wire test uses
        let path = save_image("aGk=", "image/png").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hi");
        assert!(path.ends_with(".png"));
        let _ = std::fs::remove_file(&path);
        assert!(save_image("a$k=", "image/png").is_err());
    }

    #[test]
    fn a_brief_names_the_command_and_the_background_task() {
        assert_eq!(brief(&json!({"command": "cargo test"}))["text"], "cargo test");
        let b = brief(&json!({"agent": "explore", "description": "find it", "prompt": "x", "background": true}));
        assert_eq!(b["text"], "explore · find it");
        assert_eq!(b["background"], true);
    }

    #[test]
    fn a_desktop_launch_moves_the_session_home_but_a_checkout_stays() {
        use std::path::Path;
        let install = Path::new("/Users/me/AppData/Local/Tango");
        let exe = install.join("tango-desktop.exe");
        let exe_dir = exe.parent().unwrap();
        assert!(cwd_is_desktop_launch(Path::new("/"), exe_dir, None), "Finder");
        assert!(cwd_is_desktop_launch(install, exe_dir, None), "Explorer: the install folder");
        assert!(
            cwd_is_desktop_launch(Path::new("/mnt/c/Windows/System32"), exe_dir, Some(Path::new("/mnt/c/Windows"))),
            "a system directory"
        );
        // a checkout: the executable sits under the working directory, which is the project
        let repo = Path::new("/Users/me/tango");
        let dev_exe = repo.join("desktop/src-tauri/target/debug/tango-desktop");
        assert!(!cwd_is_desktop_launch(repo, dev_exe.parent().unwrap(), None));
        assert!(!cwd_is_desktop_launch(Path::new("/Users/me/tango/desktop"), dev_exe.parent().unwrap(), None));
        assert!(!cwd_is_desktop_launch(Path::new("/Users/me"), Path::new("/usr/bin"), None), "home is a fine cwd");
    }

    #[test]
    fn the_log_dir_is_set_on_every_platform() {
        let dir = log_dir().expect("a home directory on this machine");
        assert!(dir.is_absolute(), "{}", dir.display());
        let text = dir.display().to_string();
        if cfg!(target_os = "macos") {
            assert!(text.ends_with("Library/Logs"), "{text}");
        } else if cfg!(target_os = "windows") {
            assert!(text.ends_with("Tango\\logs"), "{text}");
        } else {
            assert!(text.ends_with("tango"), "{text}");
        }
    }
}
