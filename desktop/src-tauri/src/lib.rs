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

/// A newer release than the one this window was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// The release's version without the `v`: `0.3.0`.
    pub version: String,
    /// The release page: what "Release notes" opens.
    pub notes_url: String,
    /// The package for this platform in that release, when it has one: what "Update" opens
    /// (the browser downloads it). Else the release page.
    pub download_url: String,
}

/// Where a build checks for releases: the repository the CI of this checkout publishes to.
pub const RELEASES_API: &str = "https://api.github.com/repos/cnshsliu/tango/releases/latest";

/// The versions of a release tag (`v0.3.0`, `0.3.0`): numbers only, a prerelease suffix ignored.
fn version_parts(tag: &str) -> Vec<u64> {
    tag.trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// Whether the release `tag` is newer than the running `current` (`0.2.0`). A tag that is not
/// a version is never newer.
pub fn is_newer(current: &str, tag: &str) -> bool {
    let (cur, new) = (version_parts(current), version_parts(tag));
    if new.is_empty() || !tag.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    new > cur
}

/// The release the GitHub "latest release" endpoint described, when it is newer than
/// `current`: its version, its page, and the package that fits `platform` and `arch`
/// (the names `desktop/package.sh` and `desktop/package-macos.sh` make).
pub fn update_from_release(body: &str, current: &str, platform: &str, arch: &str) -> Option<Update> {
    let v: Value = serde_json::from_str(body).ok()?;
    let tag = v["tag_name"].as_str()?;
    if !is_newer(current, tag) {
        return None;
    }
    let notes_url = v["html_url"].as_str()?.to_string();
    let wanted = package_suffix(platform, arch);
    let download_url = v["assets"]
        .as_array()?
        .iter()
        .filter_map(|a| a["browser_download_url"].as_str())
        .find(|u| wanted.iter().any(|w| u.ends_with(w)))
        .map(str::to_string)
        .unwrap_or(notes_url.clone());
    Some(Update {
        version: tag.trim_start_matches('v').to_string(),
        notes_url,
        download_url,
    })
}

/// What the package for this platform is called at the end of its file name, longest first
/// so `macos-arm64.zip` is chosen before a looser match.
fn package_suffix(platform: &str, arch: &str) -> Vec<&'static str> {
    match (platform, arch) {
        ("macos", "aarch64") => vec!["-macos-arm64.zip"],
        ("macos", _) => vec!["-macos-x64.zip"],
        ("windows", "aarch64") => vec!["_arm64-setup.exe"],
        ("windows", _) => vec!["_x64-setup.exe"],
        ("linux", "aarch64") => vec!["_aarch64.AppImage", "_arm64.deb"],
        ("linux", _) => vec!["_amd64.AppImage", "_amd64.deb"],
        _ => vec![],
    }
}

/// Ask GitHub for the latest release once a day: the answer is kept beside the shell's log
/// (`update-check.json`), so a window opened many times a day is one request, well inside
/// the API's limit for an anonymous caller. `TANGO_NO_UPDATE_CHECK` set to anything but `0`
/// never asks. Nothing here fails loudly: no network, a blocked host or a bad answer means
/// no card.
pub fn check_update(current: &str, platform: &str, arch: &str) -> Option<Update> {
    if std::env::var_os("TANGO_NO_UPDATE_CHECK").is_some_and(|v| v != "0") {
        return None;
    }
    let cache = log_dir().map(|d| d.join("update-check.json"));
    let cache = cache?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(kept) = std::fs::read_to_string(&cache) {
        if let Ok(kept) = serde_json::from_str::<Value>(&kept) {
            let fresh = kept["at"].as_u64().is_some_and(|at| now.saturating_sub(at) < 24 * 3600);
            let same_build = kept["current"].as_str() == Some(current);
            if fresh && same_build {
                return serde_json::from_value::<UpdateSaved>(kept["update"].clone())
                    .ok()
                    .filter(|u| is_newer(current, &u.version))
                    .map(Into::into);
            }
        }
    }
    let answer = ureq::get(RELEASES_API)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(8))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let update = update_from_release(&answer, current, platform, arch);
    let saved = match &update {
        Some(u) => UpdateSaved { version: u.version.clone(), notes_url: u.notes_url.clone(), download_url: u.download_url.clone() },
        None => UpdateSaved { version: String::new(), notes_url: String::new(), download_url: String::new() },
    };
    let _ = std::fs::write(
        &cache,
        serde_json::to_string(&json!({ "at": now, "current": current, "update": saved })).unwrap_or_default(),
    );
    update
}

#[derive(serde::Serialize, serde::Deserialize)]
struct UpdateSaved {
    version: String,
    notes_url: String,
    download_url: String,
}

impl From<UpdateSaved> for Update {
    fn from(u: UpdateSaved) -> Self {
        Update { version: u.version, notes_url: u.notes_url, download_url: u.download_url }
    }
}

/// Whether a URL the page asks to open is one of ours: a GitHub page or download of this
/// repository, over https, made of URL characters only (on Windows the browser is opened
/// through `cmd start`, where a `&` or a newline would be a command of its own).
pub fn is_release_url(url: &str) -> bool {
    (url.starts_with("https://github.com/cnshsliu/tango/")
        || url.starts_with("https://github-releases.githubusercontent.com/"))
        && url.chars().all(|c| c.is_ascii_alphanumeric() || "-._~/:%?=#".contains(c))
}

/// Resolve the local Swarm dashboard URL for the embedded desktop view.
///
/// Reads `swarm.dashboardPort` / optional `swarm.root` from `<home>/config.json` (default
/// `~/.tango`, overridden by `TANGO_HOME`) and the Runtime's `auth.token`. The token travels in
/// the URL fragment so it never reaches server logs or the Referer header; the embed page sends
/// it as a Bearer header. Returns `None` when the dashboard is disabled or not provisioned.
pub fn swarm_dashboard_url_from(home: &std::path::Path, env_root: Option<&str>) -> Option<String> {
    let config: Value = std::fs::read(home.join("config.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let port = config
        .pointer("/swarm/dashboardPort")
        .and_then(Value::as_u64)?;
    if port == 0 || port > u16::MAX as u64 {
        return None;
    }
    let root = env_root
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            config
                .pointer("/swarm/root")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .map(std::path::PathBuf::from)
        })
        .unwrap_or_else(|| home.join("swarm"));
    let token = std::fs::read_to_string(root.join("auth.token"))
        .ok()?
        .trim()
        .to_string();
    if token.is_empty() {
        return None;
    }
    Some(format!("http://127.0.0.1:{port}/embed#token={token}"))
}

/// The same lookup for the current machine (`HOME`/`USERPROFILE`, `TANGO_HOME`,
/// `TANGO_SWARM_HOME`).
pub fn swarm_dashboard_url() -> Option<String> {
    let default_home = home_dir().map(|h| h.join(".tango"))?;
    let home = std::env::var("TANGO_HOME")
        .ok()
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or(default_home);
    let env_root = std::env::var("TANGO_SWARM_HOME").ok();
    swarm_dashboard_url_from(&home, env_root.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_swarm_url_uses_fragment_token_and_respects_config() {
        let home = std::env::temp_dir().join(format!("tango-desktop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("swarm")).unwrap();
        assert_eq!(swarm_dashboard_url_from(&home, None), None, "missing config");
        std::fs::write(
            home.join("config.json"),
            r#"{"swarm":{"dashboardPort":0}}"#,
        )
        .unwrap();
        assert_eq!(swarm_dashboard_url_from(&home, None), None, "disabled");
        std::fs::write(
            home.join("config.json"),
            r#"{"swarm":{"dashboardPort":4123}}"#,
        )
        .unwrap();
        assert_eq!(swarm_dashboard_url_from(&home, None), None, "no token yet");
        std::fs::write(home.join("swarm/auth.token"), "tok-abc123\n").unwrap();
        assert_eq!(
            swarm_dashboard_url_from(&home, None).as_deref(),
            Some("http://127.0.0.1:4123/embed#token=tok-abc123")
        );
        let custom = home.join("elsewhere");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("auth.token"), "evtok").unwrap();
        assert_eq!(
            swarm_dashboard_url_from(&home, Some(custom.to_str().unwrap())).as_deref(),
            Some("http://127.0.0.1:4123/embed#token=evtok")
        );
        let _ = std::fs::remove_dir_all(&home);
    }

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
    fn a_newer_tag_is_an_update_and_anything_else_is_not() {
        assert!(is_newer("0.2.0", "v0.3.0"));
        assert!(is_newer("0.2.0", "0.2.1"));
        assert!(is_newer("0.2.0", "v0.10.0"), "ten is more than two");
        assert!(!is_newer("0.2.0", "v0.2.0"), "the same version");
        assert!(!is_newer("0.2.0", "v0.1.9"), "older");
        assert!(!is_newer("0.2.0", "nightly"), "not a version");
        assert!(!is_newer("0.2.0", ""));
    }

    const RELEASE: &str = r#"{
      "tag_name": "v0.3.0",
      "html_url": "https://github.com/cnshsliu/tango/releases/tag/v0.3.0",
      "assets": [
        {"browser_download_url": "https://github.com/cnshsliu/tango/releases/download/v0.3.0/Tango_0.3.0_x64-setup.exe"},
        {"browser_download_url": "https://github.com/cnshsliu/tango/releases/download/v0.3.0/Tango_0.3.0_amd64.AppImage"},
        {"browser_download_url": "https://github.com/cnshsliu/tango/releases/download/v0.3.0/Tango-0.3.0-macos-arm64.zip"},
        {"browser_download_url": "https://github.com/cnshsliu/tango/releases/download/v0.3.0/tango-0.3.0-linux-x64.tar.gz"}
      ]
    }"#;

    #[test]
    fn the_update_names_this_platform_s_package() {
        let mac = update_from_release(RELEASE, "0.2.0", "macos", "aarch64").unwrap();
        assert_eq!(mac.version, "0.3.0");
        assert!(mac.download_url.ends_with("Tango-0.3.0-macos-arm64.zip"), "{}", mac.download_url);
        assert_eq!(mac.notes_url, "https://github.com/cnshsliu/tango/releases/tag/v0.3.0");
        let win = update_from_release(RELEASE, "0.2.0", "windows", "x86_64").unwrap();
        assert!(win.download_url.ends_with("_x64-setup.exe"), "not the tarball: {}", win.download_url);
        let linux = update_from_release(RELEASE, "0.2.0", "linux", "x86_64").unwrap();
        assert!(linux.download_url.ends_with(".AppImage"), "{}", linux.download_url);
        // a platform the release has no package for gets the release page, not the wrong file
        let arm_win = update_from_release(RELEASE, "0.2.0", "windows", "aarch64").unwrap();
        assert_eq!(arm_win.download_url, arm_win.notes_url);
        // the same version, or a newer one already running: nothing to say
        assert!(update_from_release(RELEASE, "0.3.0", "macos", "aarch64").is_none());
        assert!(update_from_release(RELEASE, "1.0.0", "macos", "aarch64").is_none());
        assert!(update_from_release("{\"message\":\"API rate limit exceeded\"}", "0.2.0", "macos", "aarch64").is_none());
    }

    #[test]
    fn only_this_repository_s_urls_are_opened() {
        assert!(is_release_url("https://github.com/cnshsliu/tango/releases/tag/v0.3.0"));
        assert!(is_release_url("https://github-releases.githubusercontent.com/blob-proxy/vX"));
        assert!(!is_release_url("http://github.com/cnshsliu/tango/releases/tag/v0.3.0"), "not https");
        assert!(!is_release_url("https://evil.example/cnshsliu/tango"));
        assert!(!is_release_url("https://github.com/cnshsliu/tango/releases\n--anything"));
        assert!(!is_release_url("file:///Applications/Tango.app"));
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

    /// The real request, for a machine that has the network: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_latest_release_is_read_from_github() {
        // a version nothing has reached yet, so the answer is the latest release there is
        let u = check_update("0.0.1", std::env::consts::OS, std::env::consts::ARCH);
        eprintln!("update: {u:?}");
        if let Some(u) = u {
            assert!(is_release_url(&u.notes_url), "{}", u.notes_url);
            assert!(is_release_url(&u.download_url), "{}", u.download_url);
            assert!(is_newer("0.0.1", &u.version));
        }
    }
}
