//! Runtime-managed task workspaces for non-Git (general work) tasks.
//!
//! General-work workers do not receive a project checkout or a Git worktree.
//! Instead the Runtime gives each `(swarm, task, attempt)` a deterministic,
//! owner-only workspace beneath `<runtime>/workspaces`. Every path component is
//! created and re-validated without following links so a symlink/reparse point
//! planted in the runtime tree can never redirect a worker outside its
//! workspace.
//!
//! Non-code DAGs (research, documentation, operations) hand work from one task
//! to the next through the report a dependency published. Before a dependent
//! worker starts, the Runtime copies the verified CAS bytes of each direct
//! dependency's current-attempt report into that attempt's own workspace under
//! [`DEPENDENCY_DIR_NAME`] (see [`stage_dependency_reports`]), so the worker
//! consumes published, content-addressed evidence instead of a mutable path or
//! a peer's live workspace.

use std::fs::{DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use crate::objects::{is_valid_digest, sha256_hex, ObjectStore};
use crate::paths::SwarmRoot;

/// Maximum size of a report artifact accepted by `deliverable.add` as
/// `reportText`. Mirrors the protocol bound enforced by the Runtime.
pub const MAX_REPORT_BYTES: usize = 256 * 1024;

/// Name of the report artifact a general-work worker is expected to write.
pub const REPORT_FILE_NAME: &str = "report.md";

/// Directory inside a general-work attempt workspace where the Runtime stages
/// verified report copies handed off from the task's direct dependencies.
pub const DEPENDENCY_DIR_NAME: &str = "dependencies";

/// Upper bound on the number of dependency reports handed into one attempt
/// workspace. A plan wider than this is a Runtime bug, not a worker's problem.
pub const MAX_DEPENDENCY_REPORTS: usize = 16;

/// Upper bound on the total bytes handed into one attempt workspace.
pub const MAX_DEPENDENCY_BYTES: usize = MAX_DEPENDENCY_REPORTS * MAX_REPORT_BYTES;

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
            return Err(format!(
                "cannot inspect {label} {}: {error}",
                path.display()
            ));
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
    components: &[String],
) -> Result<(), String> {
    let canonical_root = std::fs::canonicalize(root_path).map_err(|error| {
        format!(
            "cannot canonicalize runtime root {}: {error}",
            root_path.display()
        )
    })?;
    let canonical_workspace = std::fs::canonicalize(workspace).map_err(|error| {
        format!(
            "cannot canonicalize workspace {}: {error}",
            workspace.display()
        )
    })?;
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

pub(crate) fn resolve_git_workspace(root: &SwarmRoot, swarm: &str, task: &str) -> Result<PathBuf, String> {
    safe_component("swarmId", swarm)?;
    safe_component("taskId", task)?;
    let base = absolute_root(root)?;
    require_safe_dir(&base, "runtime root")?;
    let components = ["worktrees".to_owned(), swarm.to_owned(), task.to_owned()];
    let mut path = base.clone();
    for component in &components {
        path.push(component);
        require_safe_dir(&path, "task worktree")?;
    }
    verify_workspace_containment(&base, &path, &components)?;
    Ok(path)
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
        return Err(format!(
            "{REPORT_FILE_NAME} must be a regular file, not a symlink"
        ));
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
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{REPORT_FILE_NAME} must be valid UTF-8"))?;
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
/// `report.md` artifact always wins.
///
/// `require_report_artifact` is set when the assignment says the task is
/// `workspaceKind = general`: such a task has no deliverable other than its
/// report, so a missing `report.md` fails closed instead of quietly degrading
/// to captured stdout. When false the legacy generic fallback is preserved for
/// commands that legitimately produce no report file.
pub fn capture_report(
    workspace: &Path,
    stdout: &str,
    require_report_artifact: bool,
) -> Result<ReportCapture, String> {
    if let Some(text) = read_report_file(workspace)? {
        return Ok(ReportCapture {
            text,
            source: REPORT_FILE_NAME,
        });
    }
    let trimmed = stdout.trim();
    if require_report_artifact {
        return Err(format!(
            "no {REPORT_FILE_NAME} artifact in the task workspace: a general-work task must \
             publish a report file, and captured console output cannot serve as one"
        ));
    }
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
        let kind = deliverable
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("");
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

/// Remote producers have no workspace here. Reuse an identical review copy
/// after interruption, but never repair a changed or linked copy silently.
pub fn stage_remote_review(root: &SwarmRoot, workspace: &Path, digest: &str) -> Result<(), String> {
    require_safe_dir(workspace, "review workspace")?;
    let bytes = ObjectStore::new(root)
        .read_verified(digest)
        .map_err(|error| format!("cannot verify remote report: {error}"))?;
    if bytes.len() > MAX_REPORT_BYTES || std::str::from_utf8(&bytes).unwrap_or("").trim().is_empty()
    {
        return Err("invalid remote report content".into());
    }
    if read_report_bytes(workspace)?.is_none() {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options
            .open(workspace.join(REPORT_FILE_NAME))
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
    }
    if read_report_bytes(workspace)?.as_deref() != Some(bytes.as_slice()) {
        return Err("review copy differs from published remote report".into());
    }
    Ok(())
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

/// A report the Runtime bound to a direct dependency's current attempt and
/// verified in the object CAS, ready to hand to this attempt's worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyReport {
    /// Dependency task identity, taken from the trusted `task_dependencies` edge.
    pub task_id: String,
    /// Deliverable that published that task's report for its current attempt.
    pub deliverable_id: String,
    /// SHA-256 of the report bytes as recorded in the object CAS.
    pub digest: String,
}

impl DependencyReport {
    /// Name of the copy inside [`DEPENDENCY_DIR_NAME`].
    pub fn file_name(&self) -> String {
        format!("report-{}.md", self.task_id)
    }

    /// Workspace-relative path of the copy, as shown to the worker.
    pub fn path(&self) -> String {
        format!("{DEPENDENCY_DIR_NAME}/{}", self.file_name())
    }
}

/// Turns `worker.assignment`'s `dependencyReports` (emitted by the Runtime from
/// `task_dependencies`, `deliverables` and attempt-bound `object_refs`) into the
/// handoff plan for the current attempt.
///
/// Fail-closed by design: every entry must be verified and carry a well-formed
/// digest and safe identifiers, so a general task never starts against a
/// dependency whose published report the Runtime cannot vouch for.
pub fn dependency_handoff_plan(assignment: &Value) -> Result<Vec<DependencyReport>, String> {
    let entries = match assignment.get("dependencyReports") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err("assignment dependencyReports must be an array".to_string()),
    };
    if entries.len() > MAX_DEPENDENCY_REPORTS {
        return Err(format!(
            "assignment lists {} dependencies, above the {MAX_DEPENDENCY_REPORTS}-report handoff limit",
            entries.len()
        ));
    }
    let subject = assignment
        .get("taskId")
        .and_then(Value::as_str)
        .unwrap_or("<task>");
    let mut plan: Vec<DependencyReport> = Vec::with_capacity(entries.len());
    for entry in entries {
        let task_id = entry.get("taskId").and_then(Value::as_str).unwrap_or("");
        safe_component("dependency taskId", task_id)?;
        let deliverable_id = entry
            .get("deliverableId")
            .and_then(Value::as_str)
            .unwrap_or("");
        safe_component("dependency deliverableId", deliverable_id)?;
        let digest = entry.get("digest").and_then(Value::as_str).unwrap_or("");
        if !is_valid_digest(digest) {
            return Err(format!(
                "dependency task {task_id} has invalid report digest {digest:?}"
            ));
        }
        if let Some(size) = entry.get("sizeBytes").and_then(Value::as_i64) {
            if !(1..=MAX_REPORT_BYTES as i64).contains(&size) {
                return Err(format!(
                    "dependency task {task_id} report size {size} is outside 1..={MAX_REPORT_BYTES}"
                ));
            }
        }
        if entry.get("verified").and_then(Value::as_bool) != Some(true) {
            let reason = entry
                .get("reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or("no report is bound to this dependency's current attempt");
            return Err(format!(
                "task {subject} cannot start: dependency {task_id} has no verified report ({reason})"
            ));
        }
        if plan.iter().any(|seen| seen.task_id == task_id) {
            return Err(format!(
                "dependency task {task_id} is listed twice in the assignment"
            ));
        }
        plan.push(DependencyReport {
            task_id: task_id.to_string(),
            deliverable_id: deliverable_id.to_string(),
            digest: digest.to_string(),
        });
    }
    plan.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    Ok(plan)
}

fn read_bounded(path: &Path, label: &str) -> Result<Vec<u8>, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("cannot open {label}: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_REPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {label}: {error}"))?;
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(format!(
            "{label} exceeds the {MAX_REPORT_BYTES}-byte report limit"
        ));
    }
    Ok(bytes)
}

/// A handoff copy must be a single regular file inside this attempt's workspace:
/// never a symlink or reparse point, never a hard link, never oversized.
fn validate_staged_copy(
    metadata: &std::fs::Metadata,
    report: &DependencyReport,
) -> Result<(), String> {
    if is_reparse_or_symlink(metadata) {
        return Err(format!(
            "{} must be a regular file, not a symlink",
            report.path()
        ));
    }
    if !metadata.is_file() {
        return Err(format!("{} must be a regular file", report.path()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(format!("{} must not be a hard link", report.path()));
        }
    }
    if metadata.len() == 0 || metadata.len() > MAX_REPORT_BYTES as u64 {
        return Err(format!(
            "{} has size {} bytes, outside 1..={MAX_REPORT_BYTES}",
            report.path(),
            metadata.len()
        ));
    }
    Ok(())
}

/// Copies each planned dependency report out of the verified object CAS into
/// `workspace/dependencies/`, before the worker process is spawned.
///
/// Copies are created with `create_new` and never truncated or replaced: an
/// existing file is reused only when its bytes still hash to the expected digest,
/// so retrying an attempt is idempotent while a planted file fails closed. Both
/// the CAS read and the placed file are re-hashed and the placed path is
/// re-validated against the workspace, so what the worker reads is exactly the
/// report its dependency published.
pub fn stage_dependency_reports(
    root: &SwarmRoot,
    workspace: &Path,
    plan: &[DependencyReport],
) -> Result<Vec<Value>, String> {
    if plan.is_empty() {
        return Ok(Vec::new());
    }
    if plan.len() > MAX_DEPENDENCY_REPORTS {
        return Err(format!(
            "{} dependency reports exceed the {MAX_DEPENDENCY_REPORTS}-report handoff limit",
            plan.len()
        ));
    }
    // Copies may only ever land inside the runtime-managed workspaces tree, so a
    // mistaken (or hostile) workspace argument cannot turn the handoff into a
    // write somewhere else on disk.
    let root_path = absolute_root(root)?;
    let allowed_parent = std::fs::canonicalize(root_path.join("workspaces"))
        .map_err(|error| format!("cannot resolve the workspaces tree: {error}"))?;
    let canonical_workspace = std::fs::canonicalize(workspace)
        .map_err(|error| format!("workspace {} is unusable: {error}", workspace.display()))?;
    if !canonical_workspace.starts_with(&allowed_parent) {
        return Err(format!(
            "dependency handoff target {} is not inside the runtime-managed workspaces tree",
            workspace.display()
        ));
    }
    require_safe_dir(workspace, "task workspace")?;
    let store = ObjectStore::new(root);
    let mut staged = Vec::with_capacity(plan.len());
    let mut total_bytes = 0usize;
    for report in plan {
        safe_component("dependency taskId", &report.task_id)?;
        let bytes = store.read_verified(&report.digest).map_err(|error| {
            format!(
                "dependency report {} of task {} is unavailable in the object store: {error}",
                report.digest, report.task_id
            )
        })?;
        if bytes.len() > MAX_REPORT_BYTES {
            return Err(format!(
                "dependency report {} of task {} exceeds the {MAX_REPORT_BYTES}-byte report limit",
                report.digest, report.task_id
            ));
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            format!(
                "dependency report {} of task {} is not valid UTF-8",
                report.digest, report.task_id
            )
        })?;
        if text.trim().is_empty() {
            return Err(format!(
                "dependency report {} of task {} is blank",
                report.digest, report.task_id
            ));
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_DEPENDENCY_BYTES {
            return Err(format!(
                "dependency handoff would write {total_bytes} bytes, above the {MAX_DEPENDENCY_BYTES}-byte budget"
            ));
        }
        let directory = workspace.join(DEPENDENCY_DIR_NAME);
        create_or_reuse_dir(&directory, "dependency handoff directory")?;
        let target = directory.join(report.file_name());
        match std::fs::symlink_metadata(&target) {
            Ok(metadata) => {
                validate_staged_copy(&metadata, report)?;
                let existing = read_bounded(&target, &report.path())?;
                if sha256_hex(&existing) != report.digest {
                    return Err(format!(
                        "{} already holds different bytes; refusing to overwrite a dependency handoff",
                        report.path()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
                }
                let written = (|| -> Result<(), String> {
                    let mut file = options
                        .open(&target)
                        .map_err(|error| format!("cannot create {}: {error}", report.path()))?;
                    file.write_all(&bytes)
                        .map_err(|error| format!("cannot write {}: {error}", report.path()))?;
                    file.sync_all()
                        .map_err(|error| format!("cannot flush {}: {error}", report.path()))?;
                    Ok(())
                })();
                if let Err(error) = written {
                    let _ = std::fs::remove_file(&target);
                    return Err(error);
                }
            }
            Err(error) => {
                return Err(format!("cannot inspect {}: {error}", report.path()));
            }
        }
        let metadata = std::fs::symlink_metadata(&target)
            .map_err(|error| format!("cannot inspect {}: {error}", report.path()))?;
        validate_staged_copy(&metadata, report)?;
        let placed = read_bounded(&target, &report.path())?;
        if sha256_hex(&placed) != report.digest {
            return Err(format!(
                "{} does not match its reported digest {}",
                report.path(),
                report.digest
            ));
        }
        let canonical_workspace = std::fs::canonicalize(workspace).map_err(|error| {
            format!(
                "cannot canonicalize workspace {}: {error}",
                workspace.display()
            )
        })?;
        let canonical_target = std::fs::canonicalize(&target)
            .map_err(|error| format!("cannot canonicalize {}: {error}", report.path()))?;
        let expected = canonical_workspace
            .join(DEPENDENCY_DIR_NAME)
            .join(report.file_name());
        if canonical_target != expected {
            return Err(format!(
                "{} resolves outside the task workspace",
                report.path()
            ));
        }
        staged.push(json!({
            "taskId": report.task_id,
            "deliverableId": report.deliverable_id,
            "digest": report.digest,
            "bytes": placed.len(),
            "fileName": report.file_name(),
            "path": report.path(),
        }));
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> (PathBuf, SwarmRoot) {
        let dir = std::env::temp_dir().join(format!(
            "tango-swarm-workspace-{label}-{}",
            crate::util::uuid_v4()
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
            assert!(
                error.contains("symlink") || error.contains("reparse"),
                "{error}"
            );
            assert!(!outside.join("1").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_capture_uses_file_then_meaningful_stdout_fallback() {
        let (dir, root) = temp_root("capture");
        let ws = ensure_general_workspace(&root, "s-1", "t-1", 1).unwrap();
        assert_eq!(read_report_file(&ws).unwrap(), None);
        // Legacy generic tasks keep the stdout fallback.
        let fallback = capture_report(&ws, "  analysis findings\n", false).unwrap();
        assert_eq!(fallback.source, "stdout");
        assert_eq!(fallback.text, "analysis findings");
        assert!(capture_report(&ws, "   \n", false).is_err());
        // A `workspaceKind = general` task refuses it: console output cannot serve
        // as the report.
        let error = capture_report(&ws, "  analysis findings\n", true).unwrap_err();
        assert!(error.contains("report.md"), "{error}");
        assert!(error.contains("must publish a report file"), "{error}");
        assert!(!error.contains("analysis findings"), "{error}");
        assert!(capture_report(&ws, "   \n", true).is_err());
        std::fs::write(
            ws.join(REPORT_FILE_NAME),
            "# Market report\nartifact=report.md\n",
        )
        .unwrap();
        let captured = capture_report(&ws, "ignored stdout", true).unwrap();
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
            std::fs::metadata(ws.join(REPORT_FILE_NAME))
                .unwrap()
                .nlink(),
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

    fn verified_entry(task_id: &str, body: &[u8]) -> Value {
        json!({
            "taskId": task_id,
            "title": "Collect market evidence",
            "attempt": 1,
            "deliverableId": format!("d-{task_id}"),
            "digest": sha256_hex(body),
            "sizeBytes": body.len(),
            "verified": true,
            "reason": Value::Null,
        })
    }

    #[test]
    fn dependency_plan_needs_verified_current_attempt_reports() {
        let body = b"# Market evidence\nvendor pricing checked 2026-12-27\n";
        // Legacy assignment without the field: nothing to hand off, nothing refused.
        assert_eq!(
            dependency_handoff_plan(&json!({ "taskId": "t-now" })).unwrap(),
            Vec::new()
        );
        let entry = verified_entry("t-dep", body);
        let plan =
            dependency_handoff_plan(&json!({ "taskId": "t-now", "dependencyReports": [entry] }))
                .unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].task_id, "t-dep");
        assert_eq!(plan[0].deliverable_id, "d-t-dep");
        assert_eq!(plan[0].digest, sha256_hex(body));
        assert_eq!(
            plan[0].path(),
            format!("{DEPENDENCY_DIR_NAME}/report-t-dep.md")
        );

        // Unverified bindings fail closed with the Runtime's reason.
        let unverified = json!({
            "taskId": "t-dep", "deliverableId": "d-1", "digest": sha256_hex(body),
            "verified": false, "reason": "content-addressed object failed verification"
        });
        let error = dependency_handoff_plan(
            &json!({ "taskId": "t-now", "dependencyReports": [unverified] }),
        )
        .unwrap_err();
        assert!(error.contains("has no verified report"), "{error}");
        assert!(
            error.contains("content-addressed object failed verification"),
            "{error}"
        );
        // Missing verification flag, forged digest, unsafe identifiers and duplicates.
        let mut anonymous = entry.clone();
        anonymous.as_object_mut().unwrap().remove("verified");
        assert!(dependency_handoff_plan(&json!({"dependencyReports": [anonymous]})).is_err());
        let mut forged = entry.clone();
        forged["digest"] = json!("not-a-digest");
        assert!(dependency_handoff_plan(&json!({"dependencyReports": [forged]})).is_err());
        let mut escaping = entry.clone();
        escaping["taskId"] = json!("../../etc/passwd");
        assert!(dependency_handoff_plan(&json!({"dependencyReports": [escaping]})).is_err());
        assert!(dependency_handoff_plan(&json!({
            "dependencyReports": [entry.clone(), entry]
        }))
        .unwrap_err()
        .contains("listed twice"));
        // Bounded: a wider fan-out is refused, not staged.
        let wide: Vec<Value> = (0..=MAX_DEPENDENCY_REPORTS)
            .map(|index| verified_entry(&format!("t-dep-{index}"), body))
            .collect();
        assert!(dependency_handoff_plan(&json!({ "dependencyReports": wide })).is_err());
        assert!(dependency_handoff_plan(&json!({ "dependencyReports": {"a": 1} })).is_err());
    }

    #[test]
    fn dependency_reports_stage_verified_cas_copies_and_are_idempotent() {
        let (dir, root) = temp_root("handoff");
        let store = ObjectStore::new(&root);
        let first = b"# Research: market scan\nvendor A is cheaper\n";
        let second = b"# Analysis: pricing\nvendor A wins on volume\n";
        let (first_digest, _) = store.put_bytes(first).unwrap();
        let (second_digest, _) = store.put_bytes(second).unwrap();
        let ws = ensure_general_workspace(&root, "s-1", "t-child", 1).unwrap();
        let assignment = json!({
            "taskId": "t-child",
            "dependencyReports": [
                verified_entry("t-b", second.as_slice()),
                verified_entry("t-a", first.as_slice()),
            ]
        });
        assert_eq!(assignment["dependencyReports"][0]["digest"], second_digest);
        let plan = dependency_handoff_plan(&assignment).unwrap();
        // Deterministic order regardless of assignment ordering.
        assert_eq!(
            plan.iter()
                .map(|report| report.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t-a", "t-b"]
        );
        let staged = stage_dependency_reports(&root, &ws, &plan).unwrap();
        assert_eq!(staged.len(), 2);
        assert_eq!(
            staged[0]["path"],
            format!("{DEPENDENCY_DIR_NAME}/report-t-a.md")
        );
        assert_eq!(staged[0]["digest"], first_digest);
        assert_eq!(staged[0]["bytes"], first.len());
        assert_eq!(staged[0]["deliverableId"], "d-t-a");
        let copy = ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md");
        assert_eq!(std::fs::read(&copy).unwrap(), first);
        // The handoff never masquerades as this attempt's own report.
        assert_eq!(read_report_file(&ws).unwrap(), None);
        // Staging the same attempt again reuses the verified copies.
        let again = stage_dependency_reports(&root, &ws, &plan).unwrap();
        assert_eq!(again, staged);
        // The worker's own report is still its deliverable.
        std::fs::write(
            ws.join(REPORT_FILE_NAME),
            "# Synthesis\nuses report-t-a.md\n",
        )
        .unwrap();
        let captured = capture_report(&ws, "", true).unwrap();
        assert!(captured.text.contains("uses report-t-a.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dependency_staging_refuses_forged_links_and_oversized_objects() {
        let (dir, root) = temp_root("handoff-refuse");
        let store = ObjectStore::new(&root);
        let body = b"# Research: market scan\nvendor A is cheaper\n";
        let (digest, _) = store.put_bytes(body).unwrap();
        let ws = ensure_general_workspace(&root, "s-1", "t-child", 1).unwrap();
        let plan = vec![DependencyReport {
            task_id: "t-a".to_string(),
            deliverable_id: "d-1".to_string(),
            digest: digest.clone(),
        }];

        // A file already at the target with other bytes is never overwritten.
        let target = ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md");
        std::fs::create_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();
        std::fs::write(&target, b"# Research: planted by a worker\n").unwrap();
        let error = stage_dependency_reports(&root, &ws, &plan).unwrap_err();
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"# Research: planted by a worker\n"
        );
        std::fs::remove_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();

        // A symlinked handoff directory is rejected and never followed.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            symlink(&outside, ws.join(DEPENDENCY_DIR_NAME)).unwrap();
            let error = stage_dependency_reports(&root, &ws, &plan).unwrap_err();
            assert!(
                error.contains("symlink") || error.contains("reparse"),
                "{error}"
            );
            assert!(!outside.join("report-t-a.md").exists());
            std::fs::remove_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();

            // A symlinked copy is rejected too.
            std::fs::create_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();
            std::fs::write(dir.join("decoy.md"), "decoy\n").unwrap();
            symlink(
                dir.join("decoy.md"),
                ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md"),
            )
            .unwrap();
            assert!(stage_dependency_reports(&root, &ws, &plan).is_err());
            assert_eq!(std::fs::read(dir.join("decoy.md")).unwrap(), b"decoy\n");
            std::fs::remove_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();

            // A hard-linked copy is rejected.
            std::fs::create_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();
            std::fs::write(dir.join("source.md"), "shared\n").unwrap();
            std::fs::hard_link(
                dir.join("source.md"),
                ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md"),
            )
            .unwrap();
            assert!(stage_dependency_reports(&root, &ws, &plan).is_err());
            std::fs::remove_dir_all(ws.join(DEPENDENCY_DIR_NAME)).unwrap();
        }

        // An object the store cannot verify is never copied.
        let ghost = DependencyReport {
            task_id: "t-a".to_string(),
            deliverable_id: "d-1".to_string(),
            digest: sha256_hex(b"never published"),
        };
        let error = stage_dependency_reports(&root, &ws, &[ghost]).unwrap_err();
        assert!(error.contains("unavailable in the object store"), "{error}");
        assert!(!ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md").exists());

        // Bytes edited after publication fail verification, so nothing is staged.
        std::fs::write(store.path_for(&digest), b"# Research: tampered\n").unwrap();
        let error = stage_dependency_reports(&root, &ws, &plan).unwrap_err();
        assert!(error.contains("unavailable in the object store"), "{error}");
        assert!(!ws.join(DEPENDENCY_DIR_NAME).join("report-t-a.md").exists());

        // A published object above the report limit is refused.
        let _ = std::fs::remove_dir_all(ws.join(DEPENDENCY_DIR_NAME));
        let oversized = vec![b'y'; MAX_REPORT_BYTES + 1];
        let (big_digest, _) = store.put_bytes(&oversized).unwrap();
        let big = DependencyReport {
            task_id: "t-big".to_string(),
            deliverable_id: "d-2".to_string(),
            digest: big_digest,
        };
        let error = stage_dependency_reports(&root, &ws, &[big]).unwrap_err();
        assert!(error.contains("report limit"), "{error}");
        assert!(!ws
            .join(DEPENDENCY_DIR_NAME)
            .join("report-t-big.md")
            .exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dependency_staging_is_bounded_and_confined_to_the_workspaces_tree() {
        let (dir, root) = temp_root("handoff-bound");
        let store = ObjectStore::new(&root);
        let body = b"# Evidence\n";
        let (digest, _) = store.put_bytes(body).unwrap();
        let plan: Vec<DependencyReport> = (0..=MAX_DEPENDENCY_REPORTS)
            .map(|index| DependencyReport {
                task_id: format!("t-dep-{index}"),
                deliverable_id: format!("d-{index}"),
                digest: digest.clone(),
            })
            .collect();
        let ws = ensure_general_workspace(&root, "s-1", "t-child", 1).unwrap();
        assert!(stage_dependency_reports(&root, &ws, &plan).is_err());
        assert!(!ws.join(DEPENDENCY_DIR_NAME).exists());
        // No dependencies means no directory and no work.
        assert!(stage_dependency_reports(&root, &ws, &[])
            .unwrap()
            .is_empty());
        assert!(!ws.join(DEPENDENCY_DIR_NAME).exists());
        // A target outside the runtime-managed workspaces tree is refused outright,
        // even when it looks like a plausible workspace directory.
        let outsider = dir.join("elsewhere").join(DEPENDENCY_DIR_NAME);
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        std::fs::write(&outsider, "not a directory\n").unwrap();
        let one = vec![DependencyReport {
            task_id: "t-dep-0".to_string(),
            deliverable_id: "d-0".to_string(),
            digest: digest.clone(),
        }];
        let error = stage_dependency_reports(&root, &dir.join("elsewhere"), &one).unwrap_err();
        assert!(
            error.contains("workspaces tree"),
            "handoff must not write outside the runtime tree: {error}"
        );
        assert_eq!(std::fs::read(&outsider).unwrap(), b"not a directory\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
