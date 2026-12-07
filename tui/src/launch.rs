//! `tango` entry point: the TUI binary is what `tango` on PATH runs. Interactive
//! launches open the TUI right here; every other use (one-shot prompts, task,
//! serve, --help, pipes) is handed to the Node CLI by exec, so no idle
//! launcher process stays behind in either case.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use crate::lang::t;

/// What an interactive launch asked for (mirrors src/cli.ts parseArgs).
#[derive(Debug, Default, PartialEq)]
pub struct Opts {
    pub yes: bool,
    pub readonly: bool,
    pub cont: bool,
    pub resume: Option<String>,
    /// a bare `-r`: the TUI opens the session picker first
    pub pick: bool,
    pub model: Option<String>,
    pub cwd: Option<String>,
    /// `--language zh|en|auto`: the language of the interface text, for this run only
    pub language: Option<String>,
}

/// Some(opts) when these args open the TUI; None hands them to the Node CLI,
/// which then produces exactly the behavior (and errors) it always has.
pub fn parse(args: &[String], tty: bool) -> Option<Opts> {
    let mut o = Opts::default();
    let mut rest: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-y" | "--yes" => o.yes = true,
            "--readonly" => o.readonly = true,
            "-c" | "--continue" => o.cont = true,
            "-r" | "--resume" => match it.clone().next() {
                // an id follows: resume it; nothing (or another flag) does: pick first
                Some(v) if !v.starts_with('-') => o.resume = Some(it.next().cloned().unwrap()),
                _ => o.pick = true,
            },
            "-m" | "--model" => o.model = Some(it.next()?.clone()),
            "--cwd" => o.cwd = Some(it.next()?.clone()),
            "--language" => o.language = Some(it.next()?.clone()),
            "-h" | "--help" | "-V" | "--version" | "--models" | "--sessions" => return None,
            other => rest.push(other),
        }
    }
    if let Some(l) = &o.language
        && crate::lang::parse_language(l).is_none()
    {
        return None; // Node prints what --language takes
    }
    if o.yes && o.readonly {
        return None; // Node prints the "cannot be combined" error
    }
    match rest.first() {
        Some(&"tui") => Some(o),
        None if tty => Some(o),
        _ => None,
    }
}

fn tango_dir() -> PathBuf {
    match std::env::var_os("TANGO_HOME") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".tango"),
    }
}

/// `tango -c`: the newest session that was started in `cwd`, by its meta createdAt.
/// The meta entry is always a session file's first line, and renames keep createdAt.
/// A file without a content entry — a start that was never prompted, see
/// SessionStore.sweepEmpty — is not a session and is skipped. A session of another
/// directory is never picked, however recent: `-c` continues this directory's work.
pub fn latest_session(dir: &Path, cwd: &Path) -> Option<String> {
    use std::io::BufRead;
    let mut best: Option<(String, String)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut lines = std::io::BufReader::new(file).lines();
        let Some(Ok(first)) = lines.next() else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<serde_json::Value>(&first) else {
            continue;
        };
        if meta["kind"] != "meta" {
            continue;
        }
        if !meta["cwd"].as_str().is_some_and(|c| tango_core::session::SessionStore::same_dir(c, cwd)) {
            continue;
        }
        // what was said in, sent to, handed over to or summarized in it (sessionHoldsContent)
        let holds = lines.map_while(Result::ok).any(|l| {
            [
                "\"kind\":\"message\"",
                "\"kind\":\"mail\"",
                "\"kind\":\"handoff\"",
                "\"kind\":\"compaction\"",
            ]
            .iter()
            .any(|k| l.contains(k))
        });
        if !holds {
            continue;
        }
        let Some(created) = meta["createdAt"].as_str() else {
            continue;
        };
        let id = match meta["id"].as_str() {
            Some(id) => id.to_string(),
            None => path.file_stem()?.to_string_lossy().into_owned(),
        };
        if best.as_ref().is_none_or(|(c, _)| created > c.as_str()) {
            best = Some((created.to_string(), id));
        }
    }
    best.map(|(_, id)| id)
}

/// Apply an interactive launch: working directory and the TANGO_* environment
/// the serve child reads.
pub fn apply(o: &Opts) -> Result<(), String> {
    // SAFETY (set_var): runs at startup, before any thread is spawned
    if let Some(dir) = &o.cwd {
        std::env::set_current_dir(dir).map_err(|e| format!("--cwd {dir}: {e}"))?;
    }
    if std::env::var_os("TANGO_BIN").is_none() {
        set_native_bin();
    }
    let resume = match (&o.resume, o.cont) {
        (Some(id), _) => Some(id.clone()),
        (None, true) => Some(
            latest_session(&tango_dir().join("sessions"), &std::env::current_dir().map_err(|e| e.to_string())?)
                .ok_or(t("这个目录还没有可续的会话", "no session of this directory to continue yet"))?,
        ),
        _ => None,
    };
    unsafe {
        if let Some(id) = resume {
            std::env::set_var("TANGO_RESUME", id);
        }
        if o.pick {
            std::env::set_var("TANGO_PICK_SESSION", "1");
        }
        if let Some(m) = &o.model {
            std::env::set_var("TANGO_MODEL", m);
        }
        if o.yes {
            std::env::set_var("TANGO_MODE", "auto");
        }
        if o.readonly {
            std::env::set_var("TANGO_MODE", "readonly");
        }
        // what /restart re-launches with: the flag's language outlives this process
        if let Some(l) = &o.language {
            std::env::set_var("TANGO_LANGUAGE", l);
        }
    }
    Ok(())
}

/// The session child is this binary with `serve`: `TANGO_BIN` names it unless the
/// launch environment already did (the quoted form is the one child.rs splits).
pub fn set_native_bin() {
    if std::env::var_os("TANGO_BIN").is_none()
        && let Ok(exe) = std::env::current_exe()
    {
        let s = exe.to_string_lossy().into_owned();
        let value = if s.contains(' ') { format!("\"{s}\"") } else { s };
        unsafe { std::env::set_var("TANGO_BIN", value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str], tty: bool) -> Option<Opts> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), tty)
    }

    #[test]
    fn interactive_launches_open_the_tui() {
        assert_eq!(p(&[], true), Some(Opts::default()));
        let o = p(&["-y", "-m", "x/y", "--cwd", "/tmp"], true).unwrap();
        assert!(o.yes);
        assert_eq!(o.model.as_deref(), Some("x/y"));
        assert_eq!(o.cwd.as_deref(), Some("/tmp"));
        assert!(p(&["-c"], true).unwrap().cont);
        assert_eq!(
            p(&["-r", "ab12"], true).unwrap().resume.as_deref(),
            Some("ab12")
        );
        // a bare -r picks from the list first; a following flag is not taken for an id
        let bare = p(&["-r"], true).unwrap();
        assert!(bare.pick && bare.resume.is_none());
        let then_flag = p(&["-r", "-m", "x/y"], true).unwrap();
        assert!(then_flag.pick && then_flag.model.as_deref() == Some("x/y"));
        assert!(!p(&["-c"], true).unwrap().pick);
        assert!(p(&["--readonly"], true).unwrap().readonly);
        // explicit `tui` opens it even without a terminal check
        assert!(p(&["tui"], false).is_some());
        let o = p(&["--language", "zh"], true).unwrap();
        assert_eq!(o.language.as_deref(), Some("zh"), "--language zh|en|auto, for this run");
        assert_eq!(p(&["--language", "auto"], true).unwrap().language.as_deref(), Some("auto"));
        assert_eq!(p(&["--language"], true), None, "missing value: the CLI says what it takes");
        assert_eq!(p(&["--language", "french"], true), None, "not one of them: the CLI reports it");
    }

    #[test]
    fn everything_else_goes_to_the_cli() {
        assert_eq!(p(&[], false), None, "pipes / launchd");
        assert_eq!(p(&["list", "files"], true), None, "one-shot prompt");
        for sub in ["task", "serve", "doctor"] {
            assert_eq!(p(&[sub], true), None, "{sub}");
        }
        for flag in ["-h", "--help", "-V", "--version", "--models", "--sessions"] {
            assert_eq!(p(&[flag], true), None, "{flag}");
        }
        assert_eq!(
            p(&["-y", "--readonly"], true),
            None,
            "the CLI reports the conflict"
        );
        assert_eq!(p(&["-m"], true), None, "missing value");
        assert_eq!(
            p(&["--weird"], true),
            None,
            "unknown flags are prompt text for the CLI"
        );
    }

    #[test]
    fn continue_picks_the_newest_created_session() {
        let dir = std::env::temp_dir().join(format!("tango-launch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let w = |name: &str, body: &str| std::fs::write(dir.join(name), body).unwrap();
        w(
            "old.jsonl",
            "{\"kind\":\"meta\",\"id\":\"old\",\"createdAt\":\"2026-01-01T00:00:00Z\"}\n",
        );
        // meta and junk only: a start that was never prompted is not a session
        w(
            "unused.jsonl",
            "{\"kind\":\"meta\",\"id\":\"unused\",\"createdAt\":\"2026-03-01T00:00:00Z\"}\n{}\n{\"kind\":\"model\",\"ts\":\"2026-03-01T00:00:01Z\",\"modelId\":\"x/y\"}\n",
        );
        w(
            "new.jsonl",
            "{\"kind\":\"meta\",\"id\":\"new\",\"createdAt\":\"2026-02-01T00:00:00Z\"}\n{\"kind\":\"message\",\"ts\":\"2026-02-01T00:00:01Z\",\"message\":{\"role\":\"user\",\"content\":[]}}\n",
        );
        w("junk.jsonl", "not json\n");
        w(
            "note.txt",
            "{\"kind\":\"meta\",\"id\":\"txt\",\"createdAt\":\"2027-01-01T00:00:00Z\"}\n",
        );
        assert_eq!(
            latest_session(&dir, Path::new("/")).as_deref(),
            None,
            "a session without a cwd belongs to no directory"
        );
        let set_cwd = |name: &str, cwd: &str| {
            let p = dir.join(name);
            // JSON-escape the path: Windows cwd has backslashes, which are
            // invalid inside a JSON string and would make this fixture unparsable
            let cwd = serde_json::to_string(cwd).unwrap();
            let body = std::fs::read_to_string(&p).unwrap().replacen("\"createdAt\"", &format!("\"cwd\":{cwd},\"createdAt\""), 1);
            std::fs::write(p, body).unwrap();
        };
        // the newest session ran elsewhere; this directory's newest is the older one
        set_cwd("new.jsonl", "/elsewhere");
        // old.jsonl held meta only so far (the "not a session" case above): give it a prompt
        std::fs::write(
            dir.join("old.jsonl"),
            std::fs::read_to_string(dir.join("old.jsonl")).unwrap()
                + "{\"kind\":\"message\",\"ts\":\"2026-01-01T00:00:01Z\",\"message\":{\"role\":\"user\",\"content\":[]}}\n",
        )
        .unwrap();
        set_cwd("old.jsonl", &dir.display().to_string());
        assert_eq!(
            latest_session(&dir, &dir).as_deref(),
            Some("old"),
            "the newest one of this directory that holds something"
        );
        assert_eq!(latest_session(&dir, &dir.canonicalize().unwrap()).as_deref(), Some("old"), "through a symlink");
        w(
            "onlymail.jsonl",
            "{\"kind\":\"meta\",\"id\":\"onlymail\",\"cwd\":\"/\",\"createdAt\":\"2026-04-01T00:00:00Z\"}\n{\"kind\":\"mail\",\"ts\":\"2026-04-01T00:00:01Z\",\"from\":\"x\",\"text\":\"hi\"}\n",
        );
        assert_eq!(
            latest_session(&dir, Path::new("/")).as_deref(),
            Some("onlymail"),
            "a message sent to it counts"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(latest_session(&dir, Path::new("/")), None);
    }
}
