//! A model that keeps rereading one file region is stuck, not searching.
//!
//! The wait guard already notes three calls with the exact same input. The failure this
//! catches is the one next to that: `sed -n 373,376p`, then `373,378p`, then `373,374p`,
//! then a `grep` of the same file — each call slightly different, none of them new. Five
//! such reads in a row, of one path and one region, is the point the loop hands the turn
//! to the next model in the group and leaves the repeats out of that request.

use serde_json::Value;

/// How many reads of one region in a row count as stuck.
pub const SPIN_READS: usize = 5;

/// One read the loop can put next to its neighbors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// Absolute session-log index of the assistant message that asked for this read.
    pub abs: usize,
    pub path: String,
    /// Line window, when the call named one. Absent for a whole-file grep or cat.
    pub range: Option<(u32, u32)>,
}

/// A step in the turn, oldest first. `Stop` is a write, another tool, or a harness note:
/// the run of reads cannot cross it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    Read(Region),
    Stop,
}

/// What to drop, and what to tell the next model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spin {
    /// Absolute index of the first assistant message to leave out (the one after the first
    /// message of the run). A message with several reads keeps its whole first message.
    pub drop_from: usize,
    pub count: usize,
    pub path: String,
}

/// The trailing run of same-region reads, when it is long enough to be a stuck model.
pub fn trailing(marks: &[Mark]) -> Option<Spin> {
    let anchor = match marks.last()? {
        Mark::Read(r) => r,
        Mark::Stop => return None,
    };
    let mut run: Vec<&Region> = vec![anchor];
    let mut bound = anchor.range;
    for mark in marks.iter().rev().skip(1) {
        match mark {
            Mark::Stop => break,
            Mark::Read(r) if r.path != anchor.path => break,
            Mark::Read(r) => match r.range {
                None => run.push(r),
                Some(got) => match bound {
                    None => {
                        bound = Some(got);
                        run.push(r);
                    }
                    Some(b) if same_region(got, b) => run.push(r),
                    Some(_) => break,
                },
            },
        }
    }
    if run.len() < SPIN_READS {
        return None;
    }
    // `run` is newest first. The first message of the run stays whole: drop from the
    // message after it, not from the second read (two parallel reads in one message
    // share its abs).
    let oldest = run[run.len() - 1].abs;
    let second = run[run.len() - 2].abs;
    Some(Spin {
        drop_from: if second == oldest { second + 1 } else { second },
        count: run.len(),
        path: anchor.path.clone(),
    })
}

/// Classify one tool call. Anything that is not a read-only look at a file stops the run.
pub fn mark_call(abs: usize, name: &str, input: &Value) -> Mark {
    if input["background"] == Value::Bool(true) {
        return Mark::Stop;
    }
    match name {
        "read" => {
            let path = norm_path(input["path"].as_str().unwrap_or(""));
            if path.is_empty() {
                return Mark::Stop;
            }
            let off = input["offset"].as_u64().map(|n| n as u32);
            let limit = input["limit"].as_u64().map(|n| n as u32).filter(|n| *n > 0);
            let range = match (off, limit) {
                (Some(o), Some(n)) => Some((o, o.saturating_add(n.saturating_sub(1)).max(o))),
                (Some(o), None) => Some((o, o)),
                _ => None,
            };
            Mark::Read(Region { abs, path, range })
        }
        "grep" => {
            let path = norm_path(input["path"].as_str().unwrap_or("."));
            if path.is_empty() || is_dir_path(&path) {
                // a search of a whole directory (the default `.`, or a dir): searching for
                // different symbols one after another is work, not a stuck reread
                return Mark::Stop;
            }
            Mark::Read(Region {
                abs,
                path,
                range: None,
            })
        }
        "bash" => bash_mark(abs, input["command"].as_str().unwrap_or("")),
        _ => Mark::Stop,
    }
}

fn bash_mark(abs: usize, command: &str) -> Mark {
    let command = strip_stderr(command);
    if command.trim().is_empty() || is_write(&command) || !is_reader(&command) {
        return Mark::Stop;
    }
    let Some(path) = last_path(&command) else {
        return Mark::Stop;
    };
    // a grep/rg of a directory or the whole tree searches, it does not reread one region
    let searching = tokens(&command)
        .iter()
        .any(|t| t == "grep" || t == "rg" || t.ends_with("/grep") || t.ends_with("/rg"));
    if searching && is_dir_path(path.as_str()) {
        return Mark::Stop;
    }
    Mark::Read(Region {
        abs,
        path,
        range: line_range(&command),
    })
}

/// A path that names a directory rather than one file: a trailing slash, or a last segment
/// without an extension (`crates/`, `tinode-db`, `.`). Deliberately cheap — the filesystem
/// is not consulted; a name without a dot counts as a directory.
fn is_dir_path(p: &str) -> bool {
    if p.ends_with('/') || p == "." || p == ".." {
        return true;
    }
    match p.rsplit_once('/') {
        Some((_, last)) => !last.contains('.'),
        None => !p.contains('.'),
    }
}

fn same_region(a: (u32, u32), b: (u32, u32)) -> bool {
    let (a0, a1) = (a.0.min(a.1), a.0.max(a.1));
    let (b0, b1) = (b.0.min(b.1), b.0.max(b.1));
    if a0 <= b1 && b0 <= a1 {
        return true;
    }
    let small = a1.saturating_sub(a0) <= 80 && b1.saturating_sub(b0) <= 80;
    small && a0.abs_diff(b0) <= 40
}

fn is_reader(cmd: &str) -> bool {
    const READERS: &[&str] = &[
        "sed", "grep", "rg", "cat", "head", "tail", "awk", "nl", "bat", "less", "more", "cut",
    ];
    tokens(cmd).iter().any(|t| {
        READERS.contains(&t.as_str()) || READERS.iter().any(|r| t.ends_with(&format!("/{r}")))
    })
}

fn is_write(cmd: &str) -> bool {
    if has_unquoted_gt(cmd) {
        return true;
    }
    let toks = tokens(&cmd.to_lowercase());
    const WORD: &[&str] = &[
        "rm", "mv", "cp", "tee", "mkdir", "rmdir", "touch", "chmod", "chown", "truncate", "dd",
    ];
    if toks.iter().any(|t| WORD.contains(&t.as_str())) {
        return true;
    }
    toks.windows(2).any(|w| {
        (w[0] == "sed" && w[1].starts_with("-i"))
            || (w[0] == "perl" && w[1].starts_with("-i"))
            || (w[0] == "git"
                && matches!(
                    w[1].as_str(),
                    "add" | "commit" | "push" | "reset" | "checkout" | "switch" | "rebase"
                        | "clean" | "restore"
                ))
    })
}

fn has_unquoted_gt(s: &str) -> bool {
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return true,
            _ => {}
        }
    }
    false
}

fn strip_stderr(s: &str) -> String {
    let re = regex::Regex::new(r"\s*\d*>&\d+|\s*\d*>/dev/null").unwrap();
    re.replace_all(s, "").into_owned()
}

fn tokens(cmd: &str) -> Vec<String> {
    cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .filter(|t| !t.is_empty())
        .map(|t| t.trim_matches(|c| matches!(c, '"' | '\'' | '`')).to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

fn looks_path(t: &str) -> bool {
    if t.starts_with('-') || t.contains(['*', '?', '$']) {
        return false;
    }
    if t.starts_with("http://") || t.starts_with("https://") || t == "/dev/null" {
        return false;
    }
    (t.contains('/') || t.contains('.')) && t.chars().any(|c| c.is_ascii_alphanumeric())
}

fn last_path(cmd: &str) -> Option<String> {
    tokens(cmd).into_iter().rev().find(|t| looks_path(t)).map(|t| norm_path(&t))
}

fn norm_path(t: &str) -> String {
    let t = t.trim_matches(|c| matches!(c, '"' | '\'' | '`'));
    let t = t.trim_end_matches(|c| matches!(c, ';' | ',' | ':'));
    t.strip_prefix("./").unwrap_or(t).to_string()
}

fn line_range(cmd: &str) -> Option<(u32, u32)> {
    let re = regex::Regex::new(r"(\d+)\s*,\s*(\d+)").unwrap();
    let c = re.captures(cmd)?;
    let a: u32 = c.get(1)?.as_str().parse().ok()?;
    let b: u32 = c.get(2)?.as_str().parse().ok()?;
    Some((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(abs: usize, command: &str) -> Mark {
        mark_call(abs, "bash", &json!({"command": command}))
    }

    fn read_at(abs: usize, path: &str, offset: u64, limit: u64) -> Mark {
        mark_call(abs, "read", &json!({"path": path, "offset": offset, "limit": limit}))
    }

    #[test]
    fn the_same_window_reread_is_a_spin_and_the_first_read_stays() {
        let marks = vec![
            bash(10, "sed -n 345,370p server/store/store.go"),
            bash(11, "sed -n 373,376p tinode-db/main.go"),
            bash(12, "sed -n 373,378p tinode-db/main.go"),
            bash(13, "sed -n 349,380p tinode-db/main.go | grep -n \"Init\" | head"),
            bash(14, "grep -n \"authHandler.Init\" tinode-db/main.go | head"),
            bash(15, "sed -n 373,374p tinode-db/main.go"),
        ];
        let s = trailing(&marks).unwrap();
        assert_eq!(s.path, "tinode-db/main.go");
        assert_eq!(s.drop_from, 12, "the first read of that region stays");
        assert!(s.count >= SPIN_READS);
    }

    #[test]
    fn different_searches_of_one_directory_are_not_a_spin() {
        let dir: Vec<Mark> = (0..5)
            .map(|i| mark_call(i, "grep", &json!({"path": "crates/tango-core/src", "pattern": format!("sym{i}")})))
            .collect();
        assert!(trailing(&dir).is_none());
        let shell: Vec<Mark> = (0..5).map(|i| bash(i, &format!("grep -rn \"sym{i}\" crates/"))).collect();
        assert!(trailing(&shell).is_none());
        // a bare grep tool call (no path at all) defaults to the whole directory
        let bare: Vec<Mark> = (0..5)
            .map(|i| mark_call(i, "grep", &json!({"pattern": format!("sym{i}")})))
            .collect();
        assert!(trailing(&bare).is_none());
        // but five greps of one single file still count
        let one_file: Vec<Mark> = (0..5)
            .map(|i| bash(i, &format!("grep -n \"sym{i}\" main.go")))
            .collect();
        assert!(trailing(&one_file).is_some());
    }

    #[test]
    fn parallel_reads_in_one_message_keep_the_first_message_whole() {
        let marks = vec![
            read_at(5, "a.go", 373, 4), read_at(5, "a.go", 373, 6),
            read_at(6, "a.go", 373, 8), read_at(7, "a.go", 373, 4), read_at(8, "a.go", 373, 5),
        ];
        assert_eq!(trailing(&marks).unwrap().drop_from, 6);
    }

    #[test]
    fn four_reads_are_not_enough() {
        let marks = vec![
            bash(1, "sed -n 373,376p tinode-db/main.go"),
            bash(2, "sed -n 373,378p tinode-db/main.go"),
            bash(3, "sed -n 373,380p tinode-db/main.go"),
            bash(4, "sed -n 373,374p tinode-db/main.go"),
        ];
        assert!(trailing(&marks).is_none());
    }

    #[test]
    fn the_next_chunk_of_a_long_file_is_not_a_spin() {
        let marks = vec![
            bash(1, "sed -n 1,80p tinode-db/main.go"),
            bash(2, "sed -n 81,160p tinode-db/main.go"),
            bash(3, "sed -n 161,240p tinode-db/main.go"),
            bash(4, "sed -n 241,320p tinode-db/main.go"),
            bash(5, "sed -n 321,400p tinode-db/main.go"),
        ];
        assert!(trailing(&marks).is_none());
    }

    #[test]
    fn a_different_file_or_a_write_ends_the_run() {
        let files: Vec<Mark> = (0..5)
            .map(|i| bash(i, &format!("sed -n 1,20p f{i}.go")))
            .collect();
        assert!(trailing(&files).is_none());
        let mut across = vec![
            bash(1, "sed -n 10,20p a.go"),
            bash(2, "sed -n 10,20p a.go"),
        ];
        across.push(bash(3, "echo hi > a.go"));
        across.extend([
            bash(4, "sed -n 10,20p a.go"),
            bash(5, "sed -n 10,22p a.go"),
            bash(6, "sed -n 10,24p a.go"),
        ]);
        assert!(trailing(&across).is_none(), "the write splits the run");
    }

    #[test]
    fn read_and_grep_tools_count_and_a_sliding_window_does_not() {
        let stuck = vec![
            read_at(1, "tinode-db/main.go", 370, 10),
            read_at(2, "tinode-db/main.go", 373, 8),
            mark_call(3, "grep", &json!({"path": "tinode-db/main.go", "pattern": "Init"})),
            read_at(4, "./tinode-db/main.go", 349, 30),
            read_at(5, "tinode-db/main.go", 373, 4),
        ];
        let s = trailing(&stuck).unwrap();
        assert_eq!(s.path, "tinode-db/main.go");
        assert_eq!(s.drop_from, 2);
        let chunks: Vec<Mark> = (0..5)
            .map(|i| read_at(i, "a.go", 1 + i as u64 * 2000, 2000))
            .collect();
        assert!(trailing(&chunks).is_none());
    }
}
