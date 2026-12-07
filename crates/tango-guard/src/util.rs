//! What the three guards share: reading a checkout, walking it, running git, and the word
//! match the docs rules use.
use std::path::Path;
use std::process::Command;

pub fn read(p: &Path) -> String {
    std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// Every file under `dir`, recursive, as `/`-separated paths relative to `dir`, sorted as text.
pub fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn go(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = format!("{rel}{name}");
            match e.file_type() {
                Ok(t) if t.is_dir() => go(&e.path(), &format!("{path}/"), out),
                Ok(t) if t.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    go(dir, "", &mut out);
    out.sort();
    out
}

/// `name` occurs in `text` as a word: the characters around it are neither `[0-9A-Za-z_]` nor `-`.
pub fn has_word(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let edge = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let mut at = 0;
    while let Some(i) = text[at..].find(name) {
        let s = at + i;
        let e = s + name.len();
        let before = (s == 0).then_some(None).unwrap_or_else(|| text[..s].chars().next_back());
        let after = text[e..].chars().next();
        if edge(before) && edge(after) {
            return true;
        }
        at = e.max(s + 1);
    }
    false
}

/// git's stdout ("" when git fails); `ok` tells whether it did.
pub fn git_in(root: &Path, args: &[&str]) -> (String, bool) {
    let out = Command::new("git").args(args).current_dir(root).output();
    match out {
        Ok(o) => (String::from_utf8_lossy(&o.stdout).into_owned(), o.status.success()),
        Err(_) => (String::new(), false),
    }
}

pub fn git(root: &Path, args: &[&str]) -> String {
    git_in(root, args).0
}

/// Run a program to the end, or kill it at `timeout`; `(stdout, stderr, exit code)`.
pub fn run_timeout(root: &Path, program: &str, args: &[&str], env: &[(&str, &str)], timeout: std::time::Duration) -> (String, String, Option<i32>) {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(root).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (String::new(), format!("{program}: {e}"), None),
    };
    // each pipe is drained on its own thread, so a chatty child never blocks on a full pipe
    fn drain<R: std::io::Read + Send + 'static>(mut p: Option<R>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(p) = p.as_mut() {
                let _ = p.read_to_string(&mut s);
            }
            s
        })
    }
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    match status {
        Some(s) => (out.join().unwrap_or_default(), err.join().unwrap_or_default(), s.code()),
        // killed at the deadline: don't join the drain threads — a grandchild the shell
        // spawned keeps the pipes open (e.g. `sh -c "sleep 20"`), so joining waits out
        // the grandchild's lifetime instead of the timeout. Return what arrived so far.
        None => {
            let _ = child.stdout.take();
            let _ = child.stderr.take();
            (String::new(), String::new(), None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_has_edges() {
        assert!(has_word("`tango build` and tango.", "build"));
        assert!(has_word("the path is /x/y", "/x/y"));
        assert!(!has_word("tango-builds today", "build"), "a letter after");
        assert!(!has_word("tango-build today", "build"), "a dash after");
        assert!(!has_word("rebuild today", "build"), "a letter before");
        assert!(!has_word("x-build today", "build"), "a dash before");
        assert!(has_word("build", "build"));
        assert!(!has_word("anything", ""), "the empty name matches nothing");
    }

    #[test]
    fn a_walk_lists_files_sorted_with_slashes() {
        let d = std::env::temp_dir().join(format!("tango-guard-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("b")).unwrap();
        std::fs::write(d.join("z.rs"), "").unwrap();
        std::fs::write(d.join("b/a.rs"), "").unwrap();
        assert_eq!(walk(&d), vec!["b/a.rs", "z.rs"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_timed_out_child_is_killed_and_a_quick_one_answers() {
        let root = Path::new(".");
        let (out, _, code) = run_timeout(&root, "sh", &["-c", "echo hi; echo err >&2; exit 3"], &[], std::time::Duration::from_secs(10));
        assert_eq!((out.trim(), code), ("hi", Some(3)));
        let started = std::time::Instant::now();
        let (_, _, code) = run_timeout(&root, "sh", &["-c", "sleep 20"], &[], std::time::Duration::from_millis(300));
        assert_eq!(code, None, "killed at the deadline");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
