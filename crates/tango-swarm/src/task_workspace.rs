//! Runtime-managed task workspaces for non-Git (general work) tasks.
//!
//! General-work workers do not receive a project checkout or a Git worktree.
//! Instead the Runtime gives each `(swarm, task, attempt)` a deterministic,
//! owner-only workspace beneath `<runtime>/workspaces`. Every path component is
//! created and re-validated without following links so a symlink/reparse point
//! planted in the runtime tree can never redirect a worker outside its
//! workspace.

use std::fs::{DirBuilder, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tango_swarm::objects::{is_valid_digest, sha256_hex, ObjectStore};
use tango_swarm::paths::SwarmRoot;

/// Maximum size of a report artifact accepted by `deliverable.add` as
/// `reportText`. Mirrors the protocol bound enforced by the Runtime.
pub const MAX_REPORT_BYTES: usize = 256 * 1024;

/// Name of the report artifact a general-work worker is expected to write.
pub const REPORT_FILE_NAME: &str = "report.md";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportCapture {
    pub text: String,
    /// `report.md` when captured from the artifact file, `stdout` when the
    /// generic-task fallback was used.
    pub source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReport {
    pub deliverable_id: String,
    pub digest: String,
}

fn safe_component(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 {
        return Err(format!("unsafe {label}: must be 1..=128 characters"));
    }
    if value == "." || value == ".." {
        return Err(format!("unsafe {label}: relative path segment rejected"));
    }
    if value.starts_with('.') || value.ends_with('.') {
        return Err(format!("unsafe {label}: leading or trailing dot rejected"));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "unsafe {label}: only ASCII letters, digits, '-', '_' and '.' are allowed"
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_or_symlink(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_or_symlink(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn require_safe_dir(path: &Path, label: &str) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {label} {}: {error}", path.display()))?;
    if is_reparse_or_symlink(&metadata) {
        return Err(format!(
            "{label} {} must not be a symlink or reparse point",
            path.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!("{label} {} is not a directory", path.display()));
    }
    Ok(())
}

fn create_or_reuse_dir(path: &Path, label: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => return require_safe_dir(path, label),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("cannot inspect {label} {}: {error}", path.display()));
        }
    }
    #[allow(unused_mut)]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(format!("cannot create {label} {}: {error}", path.display()));
        }
    }
    // Re-validate after creation so a concurrently planted link is rejected.
    require_safe_dir(path, label)
}

fn absolute_root(root: &SwarmRoot) -> Result<PathBuf, String> {
    let path = root.path();
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|error| format!("cannot resolve runtime root {}: {error}", path.display()))
}

fn workspace_chain(
    root: &SwarmRoot,
    swarm_id: &str,
    task_id: &str,
    attempt: i64,
) -> Result<(PathBuf, [String; 4]), String> {
    safe_component("swarmId", swarm_id)?;
    safe_component("taskId", task_id)?;
    if attempt < 1 {
        return Err(format!("unsafe attempt: {attempt} must be positive"));
    }
    let attempt = attempt.to_string();
    let root_path = absolute_root(root)?;
    require_safe_dir(&root_path, "runtime root")?;
    let components = [
        "workspaces".to_string(),
        swarm_id.to_string(),
        task_id.to_string(),
        attempt,
    ];
    let mut workspace = root_path;
    for component in &components {
        workspace = workspace.join(component);
    }
    Ok((workspace, components))
}

fn verify_workspace_containment(
    root_path: &Path,
    workspace: &Path,
    components: &[String; 4],
) -> Result<(), String> {
    let canonical_root = std::fs::canonicalize(root_path)
        .map_err(|error| format!("cannot canonicalize runtime root {}: {error}", root_path.display()))?;
    let canonical_workspace = std::fs::canonicalize(workspace)
        .map_err(|error| format!("cannot canonicalize workspace {}: {error}", workspace.display()))?;
    let mut expected = canonical_root;
    for component in components {
        expected = expected.join(component);
    }
    if canonical_workspace != expected {
        return Err(format!(
            "workspace {} escaped the runtime-managed layout (expected {})",
            canonical_workspace.display(),
            expected.display()
        ));
    }
    Ok(())
}

/// Creates (or safely reuses) `<root>/workspaces/<swarmId>/<taskId>/<attempt>`.
pub fn ensure_general_workspace(
    root: &SwarmRoot,
    swarm_id: &str,
    task_id: &str,
    attempt: i64,
) -> Result<PathBuf, String> {
    let (workspace, components) = workspace_chain(root, swarm_id, task_id, attempt)?;
    let root_path = absolute_root(root)?;
    let mut current = root_path.clone();
    for (index, component) in components.iter().enumerate() {
        current = current.join(component);
        let label = index_label(index);
        create_or_reuse_dir(&current, label)?;
    }
    verify_workspace_containment(&root_path, &workspace, &components)?;
    Ok(workspace)
}

/// Validates an existing workspace path without creating anything. Used by the
/// reviewer, which must only inspect the workspace its implementer produced.
pub fn resolve_general_workspace(
    root: &SwarmRoot,
    swarm_id: &str,
    task_id: &str,
    attempt: i64,
) -> Result<PathBuf, String> {
    let (workspace, components) = workspace_chain(root, swarm_id, task_id, attempt)?;
    let root_path = absolute_root(root)?;
    let mut current = root_path.clone();
    for (index, component) in components.iter().enumerate() {
        current = current.join(component);
        require_safe_dir(&current, index_label(index))?;
    }
    verify_workspace_containment(&root_path, &workspace, &components)?;
    Ok(workspace)
}

fn index_label(index: usize) -> &'static str {
    match index {
        0 => "workspaces root",
        1 => "swarm workspace directory",
        2 => "task workspace directory",
        _ => "attempt workspace directory",
    }
}

fn validate_report_metadata(metadata: &std::fs::Metadata) -> Result<(), String> {
    if is_reparse_or_symlink(metadata) {
        return Err(format!("{REPORT_FILE_NAME} must be a regular file, not a symlink"));
    }
    if !metadata.is_file() {
        return Err(format!("{REPORT_FILE_NAME} must be a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(format!("{REPORT_FILE_NAME} must not be a hard link"));
        }
    }
    if metadata.len() > MAX_REPORT_BYTES as u64 {
        return Err(format!(
            "{REPORT_FILE_NAME} exceeds the {MAX_REPORT_BYTES}-byte report limit"
        ));
    }
    Ok(())
}

fn read_report_bytes(workspace: &Path) -> Result<Option<Vec<u8>>, String> {
    require_safe_dir(workspace, "task workspace")?;
    let path = workspace.join(REPORT_FILE_NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!("cannot inspect {REPORT_FILE_NAME}: {error}"));
        }
    };
    validate_report_metadata(&metadata)?;
    if metadata.len() == 0 {
        return Err(format!("{REPORT_FILE_NAME} is empty"));
    }
    let canonical_workspace = std::fs::canonicalize(workspace).map_err(|error| {
        format!(
            "cannot canonicalize workspace {}: {error}",
            workspace.display()
        )
    })?;
    let canonical_report = std::fs::canonicalize(&path)
        .map_err(|error| format!("cannot canonicalize {REPORT_FILE_NAME}: {error}"))?;
    if canonical_report != canonical_workspace.join(REPORT_FILE_NAME) {
        return Err(format!(
            "{REPORT_FILE_NAME} resolves outside the task workspace"
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&path)
        .map_err(|error| format!("cannot open {REPORT_FILE_NAME} safely: {error}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|error| format!("cannot inspect opened {REPORT_FILE_NAME}: {error}"))?;
    validate_report_metadata(&opened_meta)?;
    let mut bytes = Vec::with_capacity(opened_meta.len() as usize);
    file.take(MAX_REPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {REPORT_FILE_NAME}: {error}"))?;
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(format!(
            "{REPORT_FILE_NAME} exceeds the {MAX_REPORT_BYTES}-byte report limit"
        ));
    }
    Ok(Some(bytes))
}

/// Reads and validates `report.md` from the workspace, returning `Ok(None)`
/// only when the file does not exist. Unsafe artifacts (symlinks, hard links,
/// directories, oversized, empty or non-UTF-8 files) are rejected.
pub fn read_report_file(workspace: &Path) -> Result<Option<String>, String> {
    let Some(bytes) = read_report_bytes(workspace)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{REPORT_FILE_NAME} must be valid UTF-8"))?;
    if text.trim().is_empty() {
        return Err(format!("{REPORT_FILE_NAME} is empty"));
    }
    Ok(Some(text))
}

fn truncate_to_limit(text: &str) -> String {
    if text.len() <= MAX_REPORT_BYTES {
        return text.to_string();
    }
    let mut end = MAX_REPORT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Builds the `reportText` payload for a general-work deliverable. A valid
/// `report.md` artifact wins; otherwise a meaningful stdout fallback is used
/// for generic commands that do not produce a report file.
pub fn capture_report(workspace: &Path, stdout: &str) -> Result<ReportCapture, String> {
    if let Some(text) = read_report_file(workspace)? {
        return Ok(ReportCapture {
            text,
            source: REPORT_FILE_NAME,
        });
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "no {REPORT_FILE_NAME} artifact and no meaningful worker output to report"
        ));
    }
    Ok(ReportCapture {
        text: truncate_to_limit(trimmed),
        source: "stdout",
    })
}

/// Extracts the latest report deliverable digest recorded for a task via
/// `task.get`.
pub fn latest_report_digest(task_get: &Value) -> Result<(String, String), String> {
    let deliverables = task_get
        .get("deliverables")
        .and_then(Value::as_array)
        .ok_or_else(|| "task.get response omitted deliverables".to_string())?;
    for deliverable in deliverables.iter().rev() {
        let kind = deliverable.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind != "report" {
            continue;
        }
        let Some(digest) = deliverable.get("digest").and_then(Value::as_str) else {
            continue;
        };
        if !is_valid_digest(digest) {
            return Err(format!("report deliverable has invalid digest {digest:?}"));
        }
        let id = deliverable
            .get("deliverableId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok((id, digest.to_string()));
    }
    Err("task has no report deliverable with a CAS digest".to_string())
}

/// Verifies that the workspace `report.md` still matches the report version
/// recorded in `task.get` and stored in the object CAS.
pub fn verify_report_artifact(
    root: &SwarmRoot,
    workspace: &Path,
    task_get: &Value,
) -> Result<VerifiedReport, String> {
    let (deliverable_id, digest) = latest_report_digest(task_get)?;
    let bytes = read_report_bytes(workspace)?
        .ok_or_else(|| format!("{REPORT_FILE_NAME} is missing from the task workspace"))?;
    let actual = sha256_hex(&bytes);
    if actual != digest {
        return Err(format!(
            "{REPORT_FILE_NAME} changed after submission (expected digest {digest}, found {actual})"
        ));
    }
    let stored = ObjectStore::new(root)
        .read_verified(&digest)
        .map_err(|error| format!("stored report artifact {digest} is unavailable: {error}"))?;
    if stored != bytes {
        return Err(format!(
            "stored report artifact {digest} does not match the workspace {REPORT_FILE_NAME}"
        ));
    }
    Ok(VerifiedReport {
        deliverable_id,
        digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_root(label: &str) -> (PathBuf, SwarmRoot) {
        let dir = std::env::temp_dir().join(format!(
            "tango-swarm-workspace-{label}-{}",
            tango_swarm::util::uuid_v4()
        ));
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        std::fs::create_dir_all(dir.join("db")).unwrap();
        let root = SwarmRoot::at(&dir);
        (dir, root)
    }

    #[test]
    fn workspace_path_is_deterministic_per_attempt() {
        let (dir, root) = temp_root("deterministic");
        let first = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        let again = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        let second = ensure_general_workspace(&root, "s-1", "t-1", 2).unwrap();
        assert_eq!(first, again);
        assert_ne!(first, second);
        assert_eq!(
            first,
            dir.join("workspaces").join("s-1").join("t-1").join("1")
        );
        assert!(first.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsafe_segments_and_symlinked_workspace_are_rejected() {
        let (dir, root) = temp_root("unsafe");
        assert!(ensure_general_workspace(&root, "../escape", "t-1", 1).is_err());
        assert!(ensure_general_workspace(&root, "s-1", "a/b", 1).is_err());
        assert!(ensure_general_workspace(&root, "s-1", "t-1", 0).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::create_dir_all(dir.join("workspaces").join("s-1")).unwrap();
            symlink(&outside, dir.join("workspaces").join("s-1").join("t-link")).unwrap();
            let error = ensure_general_workspace(&root, "s-1", "t-link", 1).unwrap_err();
            assert!(error.contains("symlink") || error.contains("reparse"), "{error}");
            assert!(!outside.join("1").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_capture_uses_file_then_meaningful_stdout_fallback() {
        let (dir, root) = temp_root("capture");
        let ws = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        assert_eq!(read_report_file(&ws).unwrap(), None);
        let fallback = capture_report(&ws, "  analysis findings\n").unwrap();
        assert_eq!(fallback.source, "stdout");
        assert_eq!(fallback.text, "analysis findings");
        assert!(capture_report(&ws, "   \n").is_err());
        std::fs::write(ws.join(REPORT_FILE_NAME), "# Market report\nartifact=report.md\n").unwrap();
        let captured = capture_report(&ws, "ignored stdout").unwrap();
        assert_eq!(captured.source, REPORT_FILE_NAME);
        assert!(captured.text.contains("artifact=report.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_hardlink_report_are_rejected() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let (dir, root) = temp_root("links");
        let ws = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        std::fs::write(dir.join("secret.txt"), "secret\n").unwrap();
        symlink(dir.join("secret.txt"), ws.join(REPORT_FILE_NAME)).unwrap();
        assert!(read_report_file(&ws).is_err());
        std::fs::remove_file(ws.join(REPORT_FILE_NAME)).unwrap();
        std::fs::write(dir.join("source.txt"), "hello\n").unwrap();
        std::fs::hard_link(dir.join("source.txt"), ws.join(REPORT_FILE_NAME)).unwrap();
        assert_eq!(
            std::fs::metadata(ws.join(REPORT_FILE_NAME)).unwrap().nlink(),
            2
        );
        assert!(read_report_file(&ws).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_verification_rejects_changed_report() {
        let (dir, root) = temp_root("verify");
        let ws = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        let content = b"# Report\nverified evidence\n";
        std::fs::write(ws.join(REPORT_FILE_NAME), content).unwrap();
        let store = ObjectStore::new(&root);
        let (digest, _) = store.put_bytes(content).unwrap();
        let task = json!({
            "deliverables": [
                {"deliverableId": "d-1", "kind": "report", "digest": digest}
            ]
        });
        let verified = verify_report_artifact(&root, &ws, &task).unwrap();
        assert_eq!(verified.digest, digest);
        std::fs::write(ws.join(REPORT_FILE_NAME), b"# Report\nchanged\n").unwrap();
        let error = verify_report_artifact(&root, &ws, &task).unwrap_err();
        assert!(error.contains("changed after submission"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
