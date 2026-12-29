//! Env files: `~/.tango/env` and, when present, `.env` in the current project folder.
//! KEY=VALUE lines (quoted or not, # comments, optional export). A key is looked up when used:
//! project `.env` first, then `~/.tango/env`, then the user's own environment. Each file is
//! re-read whenever it changed on disk. Children get the same layered values at spawn time via
//! child_env(), with TANGO_ENV_FROM_FILE naming what came from a file.
use crate::paths::env_file_path;
use std::collections::BTreeMap;
use std::path::Path;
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
    let modified = md.modified().ok();
    #[cfg(unix)]
    {
        let mtime = modified?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
        let size = md.len();
        let ino = std::os::unix::fs::MetadataExt::ino(&md);
        Some(format!("{mtime}:{size}:{ino}"))
    }
    #[cfg(not(unix))]
    {
        use std::hash::{Hash, Hasher};
        // Windows metadata timestamps can be too coarse for rapid atomic rewrites of the same
        // size (and rename keeps the path identity), so include the bytes in the stamp.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::fs::read(path).ok()?.hash(&mut hasher);
        let mtime = modified
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some(format!("{mtime}:{}:{:x}", md.len(), hasher.finish()))
    }
}

struct Cache {
    stamp: Option<String>,
    values: BTreeMap<String, String>,
}
static CACHE: Mutex<Option<BTreeMap<std::path::PathBuf, Cache>>> = Mutex::new(None);

/// One env file as it is on disk right now, re-read only when it changed (first line with a name wins).
fn values_at(path: &Path) -> BTreeMap<String, String> {
    let stamp = stamp_of(path);
    let mut guard = CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(BTreeMap::new);
    if let Some(c) = map.get(path) {
        if c.stamp == stamp {
            return c.values.clone();
        }
    }
    let mut values = BTreeMap::new();
    if stamp.is_some() {
        if let Ok(text) = std::fs::read_to_string(path) {
            for (name, value) in parse_env_file(&text) {
                values.entry(name).or_insert(value);
            }
        } else {
            // unreadable: not cached, the next call tries again
            map.remove(path);
            return BTreeMap::new();
        }
    }
    map.insert(
        path.to_path_buf(),
        Cache {
            stamp,
            values: values.clone(),
        },
    );
    values
}

/// `~/.tango/env` as it is right now.
pub fn env_file_values() -> BTreeMap<String, String> {
    values_at(&env_file_path())
}

/// `<dir>/.env` as it is right now; empty when there is none.
pub fn project_env_values_in(dir: &str) -> BTreeMap<String, String> {
    values_at(&Path::new(dir).join(".env"))
}

/// The current project folder's `.env` as it is right now; empty when there is none.
pub fn project_env_values() -> BTreeMap<String, String> {
    match std::env::current_dir() {
        Ok(dir) => values_at(&dir.join(".env")),
        Err(_) => BTreeMap::new(),
    }
}

/// The current project folder's `.env`, when the folder is known.
pub fn project_env_file_path() -> Option<std::path::PathBuf> {
    std::env::current_dir().ok().map(|d| d.join(".env"))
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

/// A variable's value: project `.env` first, then `~/.tango/env`, then the user's own
/// environment. A value a parent tango passed down counts as the files', so the files are asked
/// again.
pub fn env_value(name: &str) -> Option<String> {
    env_value_in(std::env::current_dir().ok().as_deref(), name)
}

/// `env_value` for a known project folder (the session's cwd), independent of the process cwd.
pub fn env_value_in(dir: Option<&Path>, name: &str) -> Option<String> {
    if let Some(dir) = dir {
        if let Some(v) = values_at(&dir.join(".env")).get(name) {
            return Some(v.clone());
        }
    }
    if let Some(v) = env_file_values().get(name) {
        return Some(v.clone());
    }
    if let Ok(v) = std::env::var(name) {
        if !from_file().contains(name) {
            return Some(v);
        }
    }
    None
}

/// The environment for a child: project `.env` beats `~/.tango/env`, both beat this process's
/// own environment; TANGO_ENV_FROM_FILE names what came from a file; inherited names the files
/// no longer have are dropped; `extra` wins over all and is never marked.
pub fn child_env(extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    child_env_for(None, extra)
}

/// `child_env` for a child that runs in `cwd`: that folder's `.env` is the project layer.
pub fn child_env_at(cwd: &str, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    child_env_for(Some(cwd), extra)
}

fn child_env_for(cwd: Option<&str>, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let project = match cwd {
        Some(dir) => project_env_values_in(dir),
        None => project_env_values(),
    };
    let mut values = env_file_values();
    for (name, value) in project {
        values.insert(name, value);
    }
    let inherited = from_file();
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    let mut names = std::collections::BTreeSet::new();
    for (name, value) in &values {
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

/// Whether `name` can be a variable in an env file or the process environment.
pub fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Encode one value for a `NAME=VALUE` line, quoted only when the bare form would not parse
/// back as the same value. Err when the value cannot be stored faithfully (a newline).
pub(crate) fn encode_env_value(value: &str) -> Result<String, String> {
    if value.contains(['\n', '\r']) {
        return Err("value must be a single line".into());
    }
    let roundtrips = |written: &str| {
        let line = format!("TEST_VAR={written}\n");
        parse_env_file(&line)
            .first()
            .is_some_and(|(_, v)| v == value)
    };
    if roundtrips(value) {
        return Ok(value.to_string());
    }
    for q in ['"', '\''] {
        if !value.contains(q) {
            let quoted = format!("{q}{value}{q}");
            if roundtrips(&quoted) {
                return Ok(quoted);
            }
        }
    }
    Err("value cannot be written to an env file (contains quotes/newlines)".into())
}

/// Write (or replace) one variable in `~/.tango/env`, creating the file mode 0600 when needed.
/// Other lines — comments, other variables — are kept. The file is replaced atomically so a
/// running tango sees a new stamp and rereads it on next use.
pub fn set_env_var(name: &str, value: &str) -> Result<std::path::PathBuf, String> {
    if !is_valid_env_name(name) {
        return Err(format!(
            "invalid variable name \"{name}\" (letters, digits and _, not starting with a digit)"
        ));
    }
    let encoded = encode_env_value(value)?;
    let path = env_file_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("{}: {e}", dir.to_string_lossy()))?;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in text.lines() {
        let is_same = parse_env_file(line).first().is_some_and(|(k, _)| k == name);
        if is_same {
            if !replaced {
                lines.push(format!("{name}={encoded}"));
                replaced = true;
            }
            continue;
        }
        lines.push(line.to_string());
    }
    if !replaced {
        lines.push(format!("{name}={encoded}"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    let tmp = path.with_extension("env.tmp");
    std::fs::write(&tmp, out).map_err(|e| format!("{}: {e}", tmp.to_string_lossy()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
    Ok(path)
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
    fn file_beats_export_then_edit_seen() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join("tango-env-file-rs");
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let project = dir.join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let prev_home = std::env::var_os("TANGO_HOME");
        let prev_key = std::env::var_os("TANGO_RS_ENV_KEY");
        let prev_marked = std::env::var_os(ENV_FROM_FILE);
        std::env::set_var("TANGO_HOME", &home);
        std::env::remove_var("TANGO_RS_ENV_KEY");
        std::env::remove_var(ENV_FROM_FILE);
        std::fs::write(home.join("env"), "TANGO_RS_ENV_KEY=from-file\n").unwrap();
        let at = Some(project.as_path());
        assert_eq!(
            env_value_in(at, "TANGO_RS_ENV_KEY").as_deref(),
            Some("from-file")
        );
        std::env::set_var("TANGO_RS_ENV_KEY", "from-shell");
        assert_eq!(
            env_value_in(at, "TANGO_RS_ENV_KEY").as_deref(),
            Some("from-file")
        );
        std::env::remove_var("TANGO_RS_ENV_KEY");
        std::fs::write(home.join("env"), "TANGO_RS_ENV_KEY=edited\n").unwrap();
        assert_eq!(
            env_value_in(at, "TANGO_RS_ENV_KEY").as_deref(),
            Some("edited")
        );
        match prev_home {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        match prev_key {
            Some(v) => std::env::set_var("TANGO_RS_ENV_KEY", v),
            None => std::env::remove_var("TANGO_RS_ENV_KEY"),
        }
        match prev_marked {
            Some(v) => std::env::set_var(ENV_FROM_FILE, v),
            None => std::env::remove_var(ENV_FROM_FILE),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn project_dotenv_beats_tango_env_beats_environment() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join("tango-project-dotenv-rs");
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let project = dir.join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let names = [
            "TANGO_HOME",
            "TANGO_ENV_FROM_FILE",
            "TANGO_RS_PROJ_KEY",
            "TANGO_RS_GLOBAL_KEY",
            "TANGO_RS_SHELL_KEY",
        ];
        let saved: Vec<_> = names
            .iter()
            .map(|n| ((*n).to_string(), std::env::var_os(n)))
            .collect();
        std::env::set_var("TANGO_HOME", &home);
        std::env::remove_var("TANGO_ENV_FROM_FILE");
        std::fs::write(
            home.join("env"),
            "TANGO_RS_PROJ_KEY=from-global\nTANGO_RS_GLOBAL_KEY=from-global\n",
        )
        .unwrap();
        std::fs::write(
            project.join(".env"),
            "TANGO_RS_PROJ_KEY=from-project\nTANGO_RS_PROJECT_ONLY=p\n",
        )
        .unwrap();
        std::env::set_var("TANGO_RS_PROJ_KEY", "from-shell");
        std::env::set_var("TANGO_RS_GLOBAL_KEY", "from-shell");
        std::env::set_var("TANGO_RS_SHELL_KEY", "from-shell");

        let at = Some(project.as_path());
        assert_eq!(
            env_value_in(at, "TANGO_RS_PROJ_KEY").as_deref(),
            Some("from-project")
        );
        assert_eq!(
            env_value_in(at, "TANGO_RS_GLOBAL_KEY").as_deref(),
            Some("from-global")
        );
        assert_eq!(
            env_value_in(at, "TANGO_RS_SHELL_KEY").as_deref(),
            Some("from-shell")
        );

        let mut extra = BTreeMap::new();
        extra.insert("TANGO_RS_PROJ_KEY".to_string(), "from-extra".into());
        let env = child_env_at(project.to_str().unwrap(), &extra);
        assert_eq!(env.get("TANGO_RS_PROJ_KEY").map(String::as_str), Some("from-extra"));
        assert_eq!(env.get("TANGO_RS_GLOBAL_KEY").map(String::as_str), Some("from-global"));
        assert_eq!(env.get("TANGO_RS_SHELL_KEY").map(String::as_str), Some("from-shell"));
        assert_eq!(env.get("TANGO_RS_PROJECT_ONLY").map(String::as_str), Some("p"));
        let marked = env.get(ENV_FROM_FILE).cloned().unwrap_or_default();
        assert!(marked.contains("TANGO_RS_GLOBAL_KEY"));
        assert!(marked.contains("TANGO_RS_PROJECT_ONLY"));
        assert!(!marked.contains("TANGO_RS_PROJ_KEY"));

        for (name, value) in saved {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_env_var_writes_replaces_and_keeps_other_lines() {
        let _guard = crate::env_guard();
        let dir = std::env::temp_dir().join(format!("tango-env-set-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", &dir);
        let path = set_env_var("LOCAL_192_168_1_20_11434_API_KEY", "sk-local-1").unwrap();
        assert_eq!(path, dir.join("env"));
        assert_eq!(
            env_file_values().get("LOCAL_192_168_1_20_11434_API_KEY").map(String::as_str),
            Some("sk-local-1")
        );
        // a second write keeps the first line and adds another
        set_env_var("OTHER_KEY", "two words").unwrap();
        let values = env_file_values();
        assert_eq!(
            values.get("LOCAL_192_168_1_20_11434_API_KEY").map(String::as_str),
            Some("sk-local-1")
        );
        assert_eq!(values.get("OTHER_KEY").map(String::as_str), Some("two words"));
        // replacing does not duplicate the name, and preserves comments
        let text = std::fs::read_to_string(dir.join("env")).unwrap();
        std::fs::write(dir.join("env"), format!("# keep me\n{text}")).unwrap();
        set_env_var("LOCAL_192_168_1_20_11434_API_KEY", "sk-local-2").unwrap();
        let text = std::fs::read_to_string(dir.join("env")).unwrap();
        assert_eq!(text.matches("LOCAL_192_168_1_20_11434_API_KEY").count(), 1);
        assert!(text.contains("# keep me"));
        assert_eq!(
            env_file_values().get("LOCAL_192_168_1_20_11434_API_KEY").map(String::as_str),
            Some("sk-local-2")
        );
        // round-trips the awkward shapes the encoder has to quote
        for v in ["a\"b\"c", "it's", " padded ", "\"quoted\""] {
            set_env_var("AWKWARD_KEY", v).unwrap();
            assert_eq!(
                env_file_values().get("AWKWARD_KEY").map(String::as_str),
                Some(v),
                "value {v:?}"
            );
        }
        assert!(set_env_var("bad name", "x").is_err());
        assert!(set_env_var("GOOD_NAME", "two\nlines").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("env")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
