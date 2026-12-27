//! Runtime secret broker primitives.
//!
//! The broker stores only references (secret name → environment variable name);
//! values live in the user's existing private `~/.tango/env` file (0600) or the
//! Runtime process environment and never enter SQLite, events, logs, backups,
//! or Worker environments. Protocol clients can list availability and manage
//! references, but there is no protocol method that returns a plaintext value.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::paths::hex;

#[derive(Debug)]
pub enum SecretError {
    Io(std::io::Error),
    Insecure(String),
    Invalid(String),
    NotFound(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::Io(e) => write!(f, "secret broker i/o error: {e}"),
            SecretError::Insecure(m) => write!(f, "secret broker refused unsafe source: {m}"),
            SecretError::Invalid(m) => write!(f, "invalid secret reference: {m}"),
            SecretError::NotFound(m) => write!(f, "secret not found: {m}"),
        }
    }
}

impl std::error::Error for SecretError {}

impl From<std::io::Error> for SecretError {
    fn from(error: std::io::Error) -> Self {
        SecretError::Io(error)
    }
}

pub fn valid_variable_name(variable: &str) -> bool {
    let mut chars = variable.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Default private env file managed by Tango (`<tango home>/env`).
pub fn default_env_file() -> PathBuf {
    crate::paths::tango_home().join("env")
}

fn read_env_file(path: &Path) -> Result<HashMap<String, String>, SecretError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(error.into()),
    };
    if !meta.file_type().is_file() {
        return Err(SecretError::Insecure(
            "secret env file must be a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != unsafe { libc::getuid() } {
            return Err(SecretError::Insecure(
                "secret env file is owned by another user".into(),
            ));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(SecretError::Insecure(
                "secret env file permissions must be 0600".into(),
            ));
        }
    }
    let text = std::fs::read_to_string(path)?;
    let mut values = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            values.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    Ok(values)
}

/// Resolves a reference value inside the Runtime process only. Callers must
/// never serialize or log the returned value.
pub fn resolve_value(
    source: &str,
    variable: &str,
    env_file: &Path,
) -> Result<Option<String>, SecretError> {
    if !valid_variable_name(variable) {
        return Err(SecretError::Invalid(
            "variable must be a valid environment variable name".into(),
        ));
    }
    match source {
        "env_file" => Ok(read_env_file(env_file)?.remove(variable)),
        "environment" => Ok(std::env::var(variable).ok()),
        other => Err(SecretError::Invalid(format!("unknown source {other:?}"))),
    }
}

/// Non-reversible availability fingerprint used only for diagnostics tests and
/// status; never exposes the underlying value.
pub fn fingerprint(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex(&digest)[..12].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_parser_ignores_comments_and_requires_private_perms() {
        let dir = std::env::temp_dir().join(format!(
            "tango-secret-unit-{}-{}",
            std::process::id(),
            uuid_like()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("env");
        std::fs::write(&file, "# comment\nFOO=bar\nBAZ=qux=eq\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let values = read_env_file(&file).unwrap();
        assert_eq!(values.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(values.get("BAZ").map(String::as_str), Some("qux=eq"));
        assert!(valid_variable_name("TKNET_API_KEY"));
        assert!(!valid_variable_name("1BAD"));
        assert!(!valid_variable_name("BAD-NAME"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                read_env_file(&file),
                Err(SecretError::Insecure(_))
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn uuid_like() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }
}
