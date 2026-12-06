//! `~/.tango/env`: KEY=VALUE lines (quoted or not, # comments, optional export).
//! A key is looked up when used: the user's own environment first, the file second, and the
//! file is re-read whenever it changed on disk. Children get the file's values at spawn time
//! via child_env(), with TANGO_ENV_FROM_FILE naming what came from the file.
use crate::paths::env_file_path;
use std::collections::BTreeMap;
use std::sync::Mutex;

pub const ENV_FROM_FILE: &str = "TANGO_ENV_FROM_FILE";

/// KEY=VALUE lines of an env file, quoted or not, # comments skipped.
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    let re =
        regex::Regex::new(r#"^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$"#).unwrap();
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if let Some(m) = re.captures(line) {
            let mut v = m.get(2).unwrap().as_str().to_string();
            if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
                || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
            {
                v = v[1..v.len() - 1].to_string();
            }
            out.push((m.get(1).unwrap().as_str().to_string(), v));
        }
    }
    out
}

fn stamp_of(path: &std::path::Path) -> Option<String> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let size = md.len();
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&md);
    #[cfg(not(unix))]
    let ino = 0u64;
    Some(format!("{mtime}:{size}:{ino}"))
}

struct Cache {
    path: std::path::PathBuf,
    stamp: String,
    values: BTreeMap<String, String>,
}
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// The file as it is on disk right now, re-read only when it changed (first line with a name wins).
pub fn env_file_values() -> BTreeMap<String, String> {
    let path = env_file_path();
    let stamp = stamp_of(&path);
    let mut guard = CACHE.lock().unwrap();
    if let Some(c) = guard.as_ref() {
        if c.path == path && Some(&c.stamp) == stamp.as_ref() {
            return c.values.clone();
        }
    }
    let mut values = BTreeMap::new();
    if stamp.is_some() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            for (name, value) in parse_env_file(&text) {
                values.entry(name).or_insert(value);
            }
        } else {
            // unreadable: not cached, the next call tries again
            *guard = None;
            return values;
        }
    }
    let cache = Cache {
        path,
        stamp: stamp.unwrap_or_default(),
        values: values.clone(),
    };
    *guard = Some(cache);
    values
}

/// Changes whenever the env file was written, replaced or removed (empty when there is none).
pub fn env_file_stamp() -> String {
    stamp_of(&env_file_path()).unwrap_or_default()
}

fn from_file() -> std::collections::BTreeSet<String> {
    std::env::var(ENV_FROM_FILE)
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// A variable's value: the user's own environment first, then the env file as it is now.
/// A value a parent tango passed down counts as the file's, so the file is asked again.
pub fn env_value(name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(name) {
        if !from_file().contains(name) {
            return Some(v);
        }
    }
    env_file_values().get(name).cloned()
}

/// The environment for a child: this process's own plus the file's current values (the user's
/// export still wins), TANGO_ENV_FROM_FILE naming what came from the file; inherited names the
/// file no longer has are dropped; `extra` wins over both and is never marked.
pub fn child_env(extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let values = env_file_values();
    let inherited = from_file();
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    let mut names = std::collections::BTreeSet::new();
    for (name, value) in &values {
        if std::env::var(name).is_ok() && !inherited.contains(name) {
            continue;
        }
        env.insert(name.clone(), value.clone());
        names.insert(name.clone());
    }
    for name in &inherited {
        if !values.contains_key(name) {
            env.remove(name);
        }
    }
    for (name, value) in extra {
        env.insert(name.clone(), value.clone());
        names.remove(name);
    }
    if names.is_empty() {
        env.remove(ENV_FROM_FILE);
    } else {
        env.insert(
            ENV_FROM_FILE.to_string(),
            names.iter().cloned().collect::<Vec<_>>().join(","),
        );
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_reads_comments_export_quotes_empty() {
        assert_eq!(
            parse_env_file("# comment\nA=1\n\nexport B = \"two words\"\nC=\nnot a line\n"),
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "".into())
            ]
        );
    }
    #[test]
    fn file_then_export_wins_then_edit_seen() {
        let _guard = crate::ENV_MUTEX.lock().unwrap();
        let dir = std::env::temp_dir().join("tango-env-file-rs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev_home = std::env::var_os("TANGO_HOME");
        let prev_key = std::env::var_os("TANGO_RS_ENV_KEY");
        std::env::set_var("TANGO_HOME", &dir);
        std::env::remove_var("TANGO_RS_ENV_KEY");
        std::fs::write(dir.join("env"), "TANGO_RS_ENV_KEY=from-file\n").unwrap();
        assert_eq!(env_value("TANGO_RS_ENV_KEY").as_deref(), Some("from-file"));
        std::env::set_var("TANGO_RS_ENV_KEY", "from-shell");
        assert_eq!(env_value("TANGO_RS_ENV_KEY").as_deref(), Some("from-shell"));
        std::env::remove_var("TANGO_RS_ENV_KEY");
        std::fs::write(dir.join("env"), "TANGO_RS_ENV_KEY=edited\n").unwrap();
        assert_eq!(env_value("TANGO_RS_ENV_KEY").as_deref(), Some("edited"));
        match prev_home {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        match prev_key {
            Some(v) => std::env::set_var("TANGO_RS_ENV_KEY", v),
            None => std::env::remove_var("TANGO_RS_ENV_KEY"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
