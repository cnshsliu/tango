//! One model's API key: where it comes from and whether/how it can be edited.
//!
//! Resolution mirrors `config::resolve_api_key`: a Grok login session owns `provider == "xai"`
//! models while logged in; otherwise an `apiKey` that is an environment-variable name is read
//! from the project `.env`, then `~/.tango/env`, then the process environment; any other
//! non-empty `apiKey` is a literal key. Literal keys are editable only where they live in the
//! user's `models.json` / `local-models.json`, never in the built-in table. The value (the
//! secret itself) is exposed only through `value()`; `source()`, errors and `Debug` never carry
//! it.

use crate::env_file::{encode_env_value, ENV_FROM_FILE};
use crate::fs_retry::rename_retry;
use crate::paths::{env_file_path, local_models_path, tango_dir};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone)]
enum Target {
    ReadOnly,
    EnvFile {
        path: PathBuf,
        var: String,
        snapshot: Option<Vec<u8>>,
    },
    LiteralJson {
        path: PathBuf,
        snapshot: Vec<u8>,
        row_index: usize,
    },
}

pub struct ModelKey {
    model: String,
    source: String,
    value: Option<String>,
    editable: bool,
    target: Target,
}

impl std::fmt::Debug for ModelKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelKey")
            .field("model", &self.model)
            .field("source", &self.source)
            .field("editable", &self.editable)
            .field(
                "value",
                &self.value.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

impl Clone for ModelKey {
    fn clone(&self) -> Self {
        Self {
            model: self.model.clone(),
            source: self.source.clone(),
            value: self.value.clone(),
            editable: self.editable,
            target: self.target.clone(),
        }
    }
}

impl ModelKey {
    /// Resolve the key for an exact model id from `config::try_load_models()`.
    pub fn lookup(model: &str, cwd: Option<&Path>) -> Result<Self, String> {
        let models = crate::config::try_load_models()?;
        let spec = models
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(model))
            .ok_or_else(|| format!("model \"{model}\" not found"))?;

        // A Grok login owns every xai model while logged in (the same rule as
        // config::resolve_api_key). Read-only: never call access_token or keep the token.
        if spec.get("provider").and_then(Value::as_str) == Some("xai")
            && crate::grok_auth::read_entry().is_some()
        {
            let source = format!(
                "Grok login session ({}) — read-only; managed with `tango login grok`",
                crate::grok_auth::auth_file().display()
            );
            return Ok(Self {
                model: model.to_string(),
                source,
                value: None,
                editable: false,
                target: Target::ReadOnly,
            });
        }

        if let Some(var) = crate::config::key_env_name(spec) {
            return Self::lookup_env(model, &var, cwd);
        }

        let literal = spec.get("apiKey").and_then(Value::as_str);
        let Some(literal) = literal else {
            let source = if spec.get("provider").and_then(Value::as_str) == Some("xai") {
                format!(
                    "no apiKey configured for {model} — log in with `tango login grok` or set apiKey (read-only)"
                )
            } else {
                format!("no apiKey configured for {model} (read-only)")
            };
            return Ok(Self {
                model: model.to_string(),
                source,
                value: None,
                editable: false,
                target: Target::ReadOnly,
            });
        };

        let models_path = tango_dir().join("models.json");
        if let Some((row_index, snapshot)) =
            literal_row_in_models(&models_path, model, literal)?
        {
            return Ok(Self {
                model: model.to_string(),
                source: format!(
                    "literal apiKey for {model} in {}",
                    models_path.display()
                ),
                value: (!literal.is_empty()).then(|| literal.to_string()),
                editable: true,
                target: Target::LiteralJson {
                    path: models_path,
                    snapshot,
                    row_index,
                },
            });
        }

        let local_path = local_models_path();
        if let Some((row_index, snapshot)) = literal_row_in_local(&local_path, model, literal)? {
            return Ok(Self {
                model: model.to_string(),
                source: format!("literal apiKey for {model} in {}", local_path.display()),
                value: (!literal.is_empty()).then(|| literal.to_string()),
                editable: true,
                target: Target::LiteralJson {
                    path: local_path,
                    snapshot,
                    row_index,
                },
            });
        }

        let is_builtin = builtin_has_id(model);
        let source = if is_builtin {
            format!("built-in model definition for {model} (read-only)")
        } else {
            format!(
                "apiKey for {model} comes from a read-only model source (not models.json or local-models.json)"
            )
        };
        Ok(Self {
            model: model.to_string(),
            source,
            value: (!literal.is_empty()).then(|| literal.to_string()),
            editable: false,
            target: Target::ReadOnly,
        })
    }

    fn lookup_env(model: &str, var: &str, cwd: Option<&Path>) -> Result<Self, String> {
        if let Some(dir) = cwd {
            let project_path = dir.join(".env");
            let bytes = read_snapshot(&project_path)?;
            if let Some(ref b) = bytes {
                let text = utf8(b, &project_path)?;
                if let Some(value) = env_value_of(text, var) {
                    return Ok(Self {
                        model: model.to_string(),
                        source: format!("{var} in {}", project_path.display()),
                        value: Some(value),
                        editable: true,
                        target: Target::EnvFile {
                            path: project_path,
                            var: var.to_string(),
                            snapshot: bytes,
                        },
                    });
                }
            }
        }

        let global_path = env_file_path();
        let global_bytes = read_snapshot(&global_path)?;
        if let Some(ref b) = global_bytes {
            let text = utf8(b, &global_path)?;
            if let Some(value) = env_value_of(text, var) {
                return Ok(Self {
                    model: model.to_string(),
                    source: format!("{var} in {}", global_path.display()),
                    value: Some(value),
                    editable: true,
                    target: Target::EnvFile {
                        path: global_path,
                        var: var.to_string(),
                        snapshot: global_bytes,
                    },
                });
            }
        }

        if let Ok(value) = std::env::var(var) {
            if !from_file_names().contains(var) {
                return Ok(Self {
                    model: model.to_string(),
                    source: format!("{var} from the process environment (read-only)"),
                    value: Some(value),
                    editable: false,
                    target: Target::ReadOnly,
                });
            }
        }

        Ok(Self {
            model: model.to_string(),
            source: format!(
                "{var} is not set (saving creates it in {})",
                global_path.display()
            ),
            value: None,
            editable: true,
            target: Target::EnvFile {
                path: global_path,
                var: var.to_string(),
                snapshot: global_bytes,
            },
        })
    }

    /// Human-readable provenance: variable name and file path, or the reason it is fixed.
    pub fn source(&self) -> String {
        self.source.clone()
    }

    /// The current secret, when one exists and is safe to hand to the local TUI. Grok login
    /// sessions intentionally return `None` (the token is never read here).
    pub fn value(&self) -> Option<&str> {
        self.value.as_deref()
    }

    /// Whether `save` can change this key.
    pub fn editable(&self) -> bool {
        self.editable
    }

    /// Persist a new key into the source this handle came from.
    pub fn save(&self, value: &str) -> Result<(), String> {
        if !self.editable {
            return Err(format!(
                "cannot save the key for {}: {} (read-only)",
                self.model, self.source
            ));
        }
        if value.trim().is_empty() {
            return Err("key value must not be empty".into());
        }
        if value.contains(['\n', '\r']) {
            return Err("key value must be a single line".into());
        }
        match &self.target {
            Target::ReadOnly => Err(format!(
                "cannot save the key for {}: {} (read-only)",
                self.model, self.source
            )),
            Target::EnvFile {
                path,
                var,
                snapshot,
            } => self.save_env(path, var, snapshot, value),
            Target::LiteralJson {
                path,
                snapshot,
                row_index,
            } => self.save_literal(path, snapshot, *row_index, value),
        }
    }

    fn save_env(
        &self,
        path: &Path,
        var: &str,
        snapshot: &Option<Vec<u8>>,
        value: &str,
    ) -> Result<(), String> {
        reject_symlink(path)?;
        let current = read_snapshot(path)?;
        if &current != snapshot {
            return Err(format!(
                "{}: changed since it was read; reload and try again",
                path.display()
            ));
        }
        let encoded = encode_env_value(value)?;
        let text = match current {
            Some(bytes) => utf8(&bytes, path)?.to_string(),
            None => String::new(),
        };
        let mut lines: Vec<String> = Vec::new();
        let mut replaced = false;
        for line in text.lines() {
            let is_same = crate::env_file::parse_env_file(line)
                .first()
                .is_some_and(|(k, _)| k == var);
            if is_same {
                if !replaced {
                    lines.push(format!("{var}={encoded}"));
                    replaced = true;
                }
                continue;
            }
            lines.push(line.to_string());
        }
        if !replaced {
            lines.push(format!("{var}={encoded}"));
        }
        let mut out = lines.join("\n");
        out.push('\n');
        write_atomic_private(path, out.as_bytes())
    }

    fn save_literal(
        &self,
        path: &Path,
        snapshot: &[u8],
        row_index: usize,
        value: &str,
    ) -> Result<(), String> {
        reject_symlink(path)?;
        let current = read_snapshot(path)?;
        let Some(bytes) = current else {
            return Err(format!(
                "{}: file is missing; reload and try again",
                path.display()
            ));
        };
        if bytes != snapshot {
            return Err(format!(
                "{}: changed since it was read; reload and try again",
                path.display()
            ));
        }
        let mut root: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("{}: invalid JSON — {e}", path.display()))?;
        let arr = root
            .as_array_mut()
            .ok_or_else(|| format!("{}: expected a JSON array", path.display()))?;
        let row = arr.get_mut(row_index).ok_or_else(|| {
            format!(
                "{}: model entry changed; reload and try again",
                path.display()
            )
        })?;
        if row.get("id").and_then(Value::as_str) != Some(self.model.as_str()) {
            return Err(format!(
                "{}: model entry changed; reload and try again",
                path.display()
            ));
        }
        row["apiKey"] = Value::String(value.to_string());
        let out = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("{}: {e}", path.display()))?
            + "\n";
        write_atomic_private(path, out.as_bytes())
    }
}

fn read_snapshot(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn utf8<'a>(bytes: &'a [u8], path: &Path) -> Result<&'a str, String> {
    std::str::from_utf8(bytes).map_err(|_| format!("{}: not valid UTF-8", path.display()))
}

fn env_value_of(text: &str, var: &str) -> Option<String> {
    crate::env_file::parse_env_file(text)
        .into_iter()
        .find(|(k, _)| k == var)
        .map(|(_, v)| v)
}

fn from_file_names() -> std::collections::HashSet<String> {
    std::env::var(ENV_FROM_FILE)
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn literal_row_in_models(
    path: &Path,
    model: &str,
    literal: &str,
) -> Result<Option<(usize, Vec<u8>)>, String> {
    let Some(bytes) = read_snapshot(path)? else {
        return Ok(None);
    };
    let Ok(Value::Array(rows)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let found = rows
        .iter()
        .enumerate()
        .rev()
        .find(|(_, row)| row.get("id").and_then(Value::as_str) == Some(model));
    if let Some((idx, row)) = found {
        if row.get("apiKey").and_then(Value::as_str) == Some(literal) {
            return Ok(Some((idx, bytes)));
        }
    }
    Ok(None)
}

fn literal_row_in_local(
    path: &Path,
    model: &str,
    literal: &str,
) -> Result<Option<(usize, Vec<u8>)>, String> {
    let Some(bytes) = read_snapshot(path)? else {
        return Ok(None);
    };
    let Ok(Value::Array(rows)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let mut seen = std::collections::HashSet::new();
    for (idx, row) in rows.iter().enumerate() {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !id.starts_with("local/") || id.len() <= "local/".len() {
            continue;
        }
        if !row
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
            || !row
                .get("baseUrl")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.trim().is_empty())
        {
            continue;
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        if id == model {
            if row.get("apiKey").and_then(Value::as_str) == Some(literal) {
                return Ok(Some((idx, bytes)));
            }
            break;
        }
    }
    Ok(None)
}

fn builtin_has_id(model: &str) -> bool {
    serde_json::from_str::<Value>(include_str!("../../../shared/builtin-models.json"))
        .ok()
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|rows| {
            rows.iter()
                .any(|row| row.get("id").and_then(Value::as_str) == Some(model))
        })
}

fn reject_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.file_type().is_symlink() => Err(format!(
            "{}: refusing to write through a symlink",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn write_atomic_private(path: &Path, data: &[u8]) -> Result<(), String> {
    reject_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("{}: no parent folder", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let base = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let mut attempts = 0;
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = parent.join(format!(".{base}.{}.{}.tmp", std::process::id(), seq));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&cand) {
            Ok(f) => break (cand, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 100 => {
                attempts += 1;
                continue;
            }
            Err(e) => return Err(format!("{}: {e}", cand.display())),
        }
    };
    let cleanup = |tmp: &Path| {
        let _ = std::fs::remove_file(tmp);
    };
    if let Err(e) = file.write_all(data) {
        drop(file);
        cleanup(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        cleanup(&tmp);
        return Err(format!("{}: {e}", tmp.display()));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) =
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        {
            cleanup(&tmp);
            return Err(format!("{}: {e}", tmp.display()));
        }
    }
    if let Err(e) = rename_retry(&tmp, path) {
        cleanup(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    struct Fixture {
        _guard: MutexGuard<'static, ()>,
        root: std::path::PathBuf,
        home: std::path::PathBuf,
        tango: std::path::PathBuf,
        project: std::path::PathBuf,
        saved: Vec<(String, Option<std::ffi::OsString>)>,
    }

    impl Fixture {
        fn new(name: &str, env_names: &[&str]) -> Self {
            let guard = crate::env_guard();
            let root = std::env::temp_dir().join(format!(
                "tango-model-key-{}-{}",
                name,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join("home");
            let tango = root.join("tango");
            let project = root.join("project");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&tango).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            let mut saved = Vec::new();
            for n in ["TANGO_HOME", "HOME", "TANGO_ENV_FROM_FILE"]
                .iter()
                .chain(env_names.iter())
            {
                saved.push(((*n).to_string(), std::env::var_os(n)));
                std::env::remove_var(n);
            }
            std::env::set_var("TANGO_HOME", &tango);
            std::env::set_var("HOME", &home);
            Self {
                _guard: guard,
                root,
                home,
                tango,
                project,
                saved,
            }
        }
        fn models(&self, rows: serde_json::Value) {
            std::fs::write(
                self.tango.join("models.json"),
                serde_json::to_string_pretty(&rows).unwrap() + "\n",
            )
            .unwrap();
        }
        fn local_models(&self, rows: serde_json::Value) {
            std::fs::write(
                self.tango.join("local-models.json"),
                serde_json::to_string_pretty(&rows).unwrap() + "\n",
            )
            .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for (name, old) in self.saved.drain(..) {
                match old {
                    Some(v) => std::env::set_var(&name, v),
                    None => std::env::remove_var(&name),
                }
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn env_prefers_project_then_global_then_process_and_saves_in_place() {
        let fx = Fixture::new("env-order", &["MODKEY_TEST_A", "MODKEY_TEST_ONLY_PROC"]);
        fx.models(serde_json::json!([
            {"id":"test/env", "provider":"test", "model":"m", "baseUrl":"http://127.0.0.1/v1", "apiKey":"MODKEY_TEST_A"},
            {"id":"test/proc", "provider":"test", "model":"m", "baseUrl":"http://127.0.0.1/v1", "apiKey":"MODKEY_TEST_ONLY_PROC"}
        ]));
        // global + process both set; project wins
        std::fs::write(
            fx.tango.join("env"),
            "# global comment\nMODKEY_TEST_A=global-dummy\nOTHER_KEY=keep-global\n",
        )
        .unwrap();
        std::fs::write(
            fx.project.join(".env"),
            "# project comment\nMODKEY_TEST_A=project-dummy\nPROJECT_OTHER=keep-project\n",
        )
        .unwrap();
        std::env::set_var("MODKEY_TEST_A", "process-dummy");
        std::env::set_var("MODKEY_TEST_ONLY_PROC", "process-only-dummy");

        let k = ModelKey::lookup("test/env", Some(&fx.project)).unwrap();
        assert_eq!(k.value(), Some("project-dummy"));
        assert!(k.editable());
        let src = k.source();
        assert!(src.contains("MODKEY_TEST_A"), "{src}");
        assert!(src.contains(&fx.project.join(".env").display().to_string()), "{src}");
        assert!(!src.contains("project-dummy"), "{src}");
        assert!(!format!("{k:?}").contains("project-dummy"));

        k.save("dummy-new-value").unwrap();
        let global = std::fs::read_to_string(fx.tango.join("env")).unwrap();
        assert_eq!(
            global,
            "# global comment\nMODKEY_TEST_A=global-dummy\nOTHER_KEY=keep-global\n"
        );
        let project = std::fs::read_to_string(fx.project.join(".env")).unwrap();
        assert_eq!(
            project,
            "# project comment\nMODKEY_TEST_A=dummy-new-value\nPROJECT_OTHER=keep-project\n"
        );
        // the cached/next lookup sees the new value
        let k2 = ModelKey::lookup("test/env", Some(&fx.project)).unwrap();
        assert_eq!(k2.value(), Some("dummy-new-value"));

        // without the project layer, global wins and saving edits global
        let k = ModelKey::lookup("test/env", None).unwrap();
        assert_eq!(k.value(), Some("global-dummy"));
        assert!(k.editable());
        let src = k.source();
        assert!(src.contains("MODKEY_TEST_A"), "{src}");
        assert!(src.contains(&fx.tango.join("env").display().to_string()), "{src}");
        k.save("global-new").unwrap();
        let global = std::fs::read_to_string(fx.tango.join("env")).unwrap();
        assert!(global.contains("OTHER_KEY=keep-global"));
        assert!(global.contains("# global comment"));
        assert!(global.contains("MODKEY_TEST_A=global-new"));
        assert!(!global.contains("global-dummy"));
        let project = std::fs::read_to_string(fx.project.join(".env")).unwrap();
        assert!(project.contains("MODKEY_TEST_A=dummy-new-value"), "project untouched");

        // process-only is readable but not editable
        std::fs::remove_file(fx.project.join(".env")).unwrap();
        let k = ModelKey::lookup("test/proc", Some(&fx.project)).unwrap();
        assert_eq!(k.value(), Some("process-only-dummy"));
        assert!(!k.editable());
        let src = k.source();
        assert!(src.contains("MODKEY_TEST_ONLY_PROC"), "{src}");
        assert!(src.contains("process"), "{src}");
        let err = k.save("x").unwrap_err();
        assert!(!err.contains("process-only-dummy"), "{err}");
    }

    #[test]
    fn missing_env_defaults_to_creating_global_and_preserves_others() {
        let fx = Fixture::new("missing", &["MODKEY_TEST_MISSING"]);
        fx.models(serde_json::json!([{
            "id":"test/missing", "provider":"test", "model":"m",
            "baseUrl":"http://127.0.0.1/v1", "apiKey":"MODKEY_TEST_MISSING"
        }]));
        std::fs::write(
            fx.tango.join("env"),
            "# keep\nUNRELATED=yes\nOTHER_VAR=dummy-other\n",
        )
        .unwrap();
        let k = ModelKey::lookup("test/missing", Some(&fx.project)).unwrap();
        assert_eq!(k.value(), None);
        assert!(k.editable());
        let src = k.source();
        assert!(src.contains("MODKEY_TEST_MISSING"), "{src}");
        assert!(src.contains(&fx.tango.join("env").display().to_string()), "{src}");
        k.save("dummy\"quoted").unwrap();
        let text = std::fs::read_to_string(fx.tango.join("env")).unwrap();
        assert!(text.contains("# keep"));
        assert!(text.contains("UNRELATED=yes"));
        assert!(text.contains("OTHER_VAR=dummy-other"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fx.tango.join("env")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let k2 = ModelKey::lookup("test/missing", Some(&fx.project)).unwrap();
        assert_eq!(k2.value(), Some("dummy\"quoted"));
        drop(fx);

        // when the env file does not exist at all, save creates it
        let fx2 = Fixture::new("missing-create", &["MODKEY_TEST_MISSING2"]);
        fx2.models(serde_json::json!([{
            "id":"test/missing", "provider":"test", "model":"m",
            "baseUrl":"http://127.0.0.1/v1", "apiKey":"MODKEY_TEST_MISSING2"
        }]));
        let k = ModelKey::lookup("test/missing", Some(&fx2.project)).unwrap();
        assert_eq!(k.value(), None);
        assert!(k.editable());
        k.save("created-dummy").unwrap();
        let text = std::fs::read_to_string(fx2.tango.join("env")).unwrap();
        assert!(text.contains("MODKEY_TEST_MISSING2=created-dummy"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fx2.tango.join("env")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn literal_keys_edit_their_json_file_in_place_and_stay_private() {
        let fx = Fixture::new("literal", &["MODKEY_TEST_ENVNAME"]);
        fx.models(serde_json::json!([
            {
                "id":"test/literal", "provider":"test", "model":"m",
                "baseUrl":"http://127.0.0.1/v1", "apiKey":"dummy-secret-one",
                "contextWindow":12345, "custom":{"keep":true}
            },
            {"id":"test/other", "provider":"test", "model":"m", "apiKey":"dummy-keep-other"}
        ]));
        let k = ModelKey::lookup("test/literal", None).unwrap();
        assert_eq!(k.value(), Some("dummy-secret-one"));
        assert!(k.editable());
        let src = k.source();
        assert!(src.contains(&fx.tango.join("models.json").display().to_string()), "{src}");
        assert!(!src.contains("dummy-secret-one"), "{src}");
        assert!(!format!("{k:?}").contains("dummy-secret-one"));
        k.save("dummy-secret-two").unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(fx.tango.join("models.json")).unwrap())
                .unwrap();
        assert_eq!(saved[0]["apiKey"], "dummy-secret-two");
        assert_eq!(saved[0]["custom"]["keep"], true);
        assert_eq!(saved[0]["contextWindow"], 12345);
        assert_eq!(saved[1]["apiKey"], "dummy-keep-other");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fx.tango.join("models.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // local-models.json literal key (e.g. "local") edits there as well
        fx.local_models(serde_json::json!([
            {
                "id":"local/dummy", "provider":"local", "model":"dummy",
                "baseUrl":"http://127.0.0.1:11434/v1", "apiKey":"local",
                "cost":{"input":0,"output":0}
            },
            {
                "id":"local/dummy2", "provider":"local", "model":"dummy2",
                "baseUrl":"http://127.0.0.1:11435/v1", "apiKey":"other-literal"
            }
        ]));
        let k = ModelKey::lookup("local/dummy", None).unwrap();
        assert_eq!(k.value(), Some("local"));
        assert!(k.editable());
        let src = k.source();
        assert!(
            src.contains(&fx.tango.join("local-models.json").display().to_string()),
            "{src}"
        );
        k.save("dummy-local-key").unwrap();
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(fx.tango.join("local-models.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved[0]["apiKey"], "dummy-local-key");
        assert_eq!(saved[1]["apiKey"], "other-literal");
    }

    #[test]
    fn stale_writes_are_rejected_without_touching_the_file() {
        let fx = Fixture::new("stale", &["MODKEY_STALE_ENV"]);
        fx.models(serde_json::json!([
            {"id":"test/stale-lit", "provider":"test", "model":"m", "apiKey":"dummy-old-lit"},
            {"id":"test/stale-env", "provider":"test", "model":"m", "apiKey":"MODKEY_STALE_ENV"}
        ]));
        std::fs::write(fx.tango.join("env"), "MODKEY_STALE_ENV=dummy-old-env\n").unwrap();

        let lit = ModelKey::lookup("test/stale-lit", None).unwrap();
        // external edit after lookup
        std::fs::write(
            fx.tango.join("models.json"),
            r#"[{"id":"test/stale-lit","provider":"test","model":"m","apiKey":"dummy-external"},{"id":"test/stale-env","provider":"test","model":"m","apiKey":"MODKEY_STALE_ENV"}]"#,
        )
        .unwrap();
        let err = lit.save("dummy-new-lit").unwrap_err();
        assert!(err.to_lowercase().contains("changed"), "{err}");
        assert!(!err.contains("dummy-old-lit"));
        assert!(!err.contains("dummy-new-lit"));
        assert!(!err.contains("dummy-external"));
        let disk = std::fs::read_to_string(fx.tango.join("models.json")).unwrap();
        assert!(disk.contains("dummy-external"));
        assert!(!disk.contains("dummy-new-lit"));

        let envk = ModelKey::lookup("test/stale-env", None).unwrap();
        std::fs::write(
            fx.tango.join("env"),
            "MODKEY_STALE_ENV=dummy-external-env\nOTHER=added\n",
        )
        .unwrap();
        let err = envk.save("dummy-new-env").unwrap_err();
        assert!(err.to_lowercase().contains("changed"), "{err}");
        assert!(!err.contains("dummy-old-env"));
        assert!(!err.contains("dummy-new-env"));
        let disk = std::fs::read_to_string(fx.tango.join("env")).unwrap();
        assert_eq!(
            disk,
            "MODKEY_STALE_ENV=dummy-external-env\nOTHER=added\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_targets_are_rejected() {
        let fx = Fixture::new("symlink", &["MODKEY_SYMLINK_ENV"]);
        // env symlink
        let real_env = fx.root.join("real-env");
        std::fs::write(&real_env, "MODKEY_SYMLINK_ENV=dummy-real-env\n").unwrap();
        std::os::unix::fs::symlink(&real_env, fx.tango.join("env")).unwrap();
        // models.json symlink
        let real_models = fx.root.join("real-models.json");
        std::fs::write(
            &real_models,
            r#"[{"id":"test/sym-env","provider":"test","model":"m","apiKey":"MODKEY_SYMLINK_ENV"},{"id":"test/sym-lit","provider":"test","model":"m","apiKey":"dummy-sym-lit"}]"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&real_models, fx.tango.join("models.json")).unwrap();

        let k = ModelKey::lookup("test/sym-env", None).unwrap();
        assert_eq!(k.value(), Some("dummy-real-env"));
        let err = k.save("dummy-new-env").unwrap_err();
        assert!(err.to_lowercase().contains("symlink"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&real_env).unwrap(),
            "MODKEY_SYMLINK_ENV=dummy-real-env\n"
        );

        let k = ModelKey::lookup("test/sym-lit", None).unwrap();
        let err = k.save("dummy-new-lit").unwrap_err();
        assert!(err.to_lowercase().contains("symlink"), "{err}");
        assert!(std::fs::read_to_string(&real_models)
            .unwrap()
            .contains("dummy-sym-lit"));
    }

    #[test]
    fn grok_login_owns_xai_models_read_only_and_never_exposes_its_token() {
        let fx = Fixture::new("grok", &["XAI_API_KEY"]);
        fx.models(serde_json::json!([{
            "id":"xai/test-grok", "provider":"xai", "model":"dummy-grok",
            "baseUrl":"https://api.x.ai/v1", "apiKey":"XAI_API_KEY"
        }]));
        // seed a fresh cache so try_load_models does not try the network
        std::fs::create_dir_all(fx.tango.join("cache")).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        std::fs::write(
            fx.tango.join("cache").join("grok-models.json"),
            serde_json::json!({"at": now, "ids": ["dummy-grok"], "models": []}).to_string(),
        )
        .unwrap();
        // dummy auth entry for the Grok CLI's key
        std::fs::create_dir_all(fx.home.join(".grok")).unwrap();
        let auth = serde_json::json!({
            crate::grok_auth::key(): {
                "key": "dummy-grok-token-do-not-leak",
                "expires_at": "2099-01-01T00:00:00.000000Z"
            }
        });
        std::fs::write(
            fx.home.join(".grok").join("auth.json"),
            serde_json::to_string_pretty(&auth).unwrap(),
        )
        .unwrap();
        std::env::set_var("XAI_API_KEY", "dummy-xai-env-should-not-win");
        std::fs::write(fx.tango.join("env"), "XAI_API_KEY=dummy-file-should-not-win\n").unwrap();

        let k = ModelKey::lookup("xai/test-grok", None).unwrap();
        assert_eq!(k.value(), None, "the token is never read here");
        assert!(!k.editable());
        let src = k.source();
        assert!(src.to_lowercase().contains("grok"), "{src}");
        assert!(src.contains(&fx.home.join(".grok").join("auth.json").display().to_string()), "{src}");
        assert!(!src.contains("dummy-grok-token"));
        assert!(!src.contains("dummy-xai-env"));
        let dbg = format!("{k:?}");
        assert!(!dbg.contains("dummy-grok-token"));
        assert!(!dbg.contains("dummy-xai-env"));
        let err = k.save("dummy-new").unwrap_err();
        assert!(!err.contains("dummy-grok-token"));

        // without a login, the same xai model uses its env variable normally
        std::fs::remove_file(fx.home.join(".grok").join("auth.json")).unwrap();
        let k = ModelKey::lookup("xai/test-grok", None).unwrap();
        assert_eq!(k.value(), Some("dummy-file-should-not-win"));
        assert!(k.editable());
    }

    #[test]
    fn exact_id_and_forbidden_values_are_handled() {
        let fx = Fixture::new("exact", &[]);
        fx.models(serde_json::json!([
            {"id":"test/exact", "provider":"test", "model":"m", "apiKey":"dummy-exact"}
        ]));
        assert!(ModelKey::lookup("test/exac", None).is_err());
        assert!(ModelKey::lookup("test/exact-extra", None).is_err());
        assert!(ModelKey::lookup("test/exact", None).is_ok());
        let k = ModelKey::lookup("test/exact", None).unwrap();
        assert!(k.save("two\nlines").is_err());
        assert!(k.save("").is_err());
        // a failed save did not modify the file
        assert!(std::fs::read_to_string(fx.tango.join("models.json"))
            .unwrap()
            .contains("dummy-exact"));
    }
}
