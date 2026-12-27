use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Unix(PathBuf),
    NamedPipe(String),
}

impl Endpoint {
    pub fn as_str(&self) -> String {
        match self {
            Endpoint::Unix(p) => p.to_string_lossy().into_owned(),
            Endpoint::NamedPipe(n) => n.clone(),
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.starts_with(r"\\.\pipe\") {
            Endpoint::NamedPipe(s.into())
        } else {
            Endpoint::Unix(PathBuf::from(s))
        }
    }
}

#[derive(Debug, Clone)]
pub struct SwarmRoot {
    path: PathBuf,
}

impl SwarmRoot {
    pub fn at(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn resolve_with_config(
        explicit: Option<&Path>,
        config_root: Option<&Path>,
        home_override: Option<&Path>,
    ) -> Self {
        if let Some(p) = explicit {
            return Self::at(p);
        }
        if let Ok(p) = std::env::var("TANGO_SWARM_HOME") {
            if !p.is_empty() {
                return Self::at(p);
            }
        }
        if let Some(p) = config_root {
            if !p.as_os_str().is_empty() {
                return Self::at(p);
            }
        }
        let home = home_override
            .map(|p| p.to_path_buf())
            .unwrap_or_else(tango_home);
        Self::at(home.join("swarm"))
    }

    pub fn resolve(explicit: Option<&Path>, home_override: Option<&Path>) -> Self {
        Self::resolve_with_config(explicit, None, home_override)
    }

    pub fn from_env_or_home(home_override: Option<&Path>) -> Self {
        Self::resolve_with_config(None, None, home_override)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn db_dir(&self) -> PathBuf {
        self.path.join("db")
    }

    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join("swarm.db")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.path.join("run")
    }

    pub fn default_socket(&self) -> PathBuf {
        self.run_dir().join("r.sock")
    }

    pub fn endpoint(&self) -> Endpoint {
        let normalized = normalize_for_hash(&self.path);
        #[cfg(unix)]
        {
            let original = self.default_socket();
            let normalized_socket = normalized.join("run").join("r.sock");
            if original.as_os_str().len() <= 100 {
                // Prefer the canonical spelling when both fit (symlink/target share one socket).
                // If canonicalization expanded an OS alias past the limit (e.g. macOS
                // /var -> /private/var), keep the original short path.
                if normalized_socket.as_os_str().len() <= 100 {
                    return Endpoint::Unix(normalized_socket);
                }
                return Endpoint::Unix(original);
            }
            let h = hex(&Sha256::digest(normalized.to_string_lossy().as_bytes()));
            Endpoint::Unix(PathBuf::from(format!(
                "/tmp/tango-swarm-{}-{}.sock",
                unsafe { libc::getuid() },
                &h[..12]
            )))
        }
        #[cfg(windows)]
        {
            let h = hex(&Sha256::digest(normalized.to_string_lossy().as_bytes()));
            Endpoint::NamedPipe(format!(r"\\.\pipe\tango-swarm-{}", &h[..16]))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = normalized;
            Endpoint::Unix(self.default_socket())
        }
    }

    pub fn runtime_lock(&self) -> PathBuf {
        self.path.join("runtime.lock")
    }

    pub fn start_lock(&self) -> PathBuf {
        self.path.join("start.lock")
    }

    pub fn runtime_meta(&self) -> PathBuf {
        self.path.join("runtime.json")
    }

    pub fn auth_token(&self) -> PathBuf {
        self.path.join("auth.token")
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.path.join("objects")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.path.join("backups")
    }

    pub fn restore_dir(&self) -> PathBuf {
        self.path.join("restore")
    }

    pub fn upgrade_state(&self) -> PathBuf {
        self.path.join("upgrade.json")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for p in [
            self.path.clone(),
            self.db_dir(),
            self.run_dir(),
            self.objects_dir(),
            self.objects_dir().join("tmp"),
            self.backups_dir(),
            self.restore_dir(),
            self.path.join("logs"),
        ] {
            std::fs::create_dir_all(&p)?;
            restrict_root_permissions(&p)?;
        }
        Ok(())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Deterministic path normalizer used for endpoint hashing.
///
/// Relative paths are made absolute against the current directory, `.` and
/// `..` are folded lexically, the deepest existing ancestor is canonicalized
/// (resolving symlinks and OS-level aliases), and the remaining components are
/// re-appended. The result is identical before and after the root directory is
/// created and across symlink spellings of the same location.
fn normalize_for_hash(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::path::Component;

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    };

    let mut prefix = PathBuf::new();
    let mut parts: Vec<OsString> = Vec::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(p) => prefix.push(p.as_os_str()),
            Component::RootDir => prefix.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(name) => parts.push(name.to_os_string()),
        }
    }
    let mut full = prefix;
    for part in &parts {
        full.push(part);
    }

    // Walk up from the full path to the deepest ancestor that canonicalizes.
    let mut candidate = full.clone();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canon) = std::fs::canonicalize(&candidate) {
            let mut out = canon;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match candidate.file_name() {
            Some(name) => {
                tail.push(name.to_os_string());
                if !candidate.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    full
}

/// The effective Tango home directory: `TANGO_HOME`, otherwise
/// `%USERPROFILE%\.tango` on Windows or `$HOME/.tango` on Unix.
pub fn tango_home() -> PathBuf {
    if let Ok(p) = std::env::var("TANGO_HOME") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    #[cfg(windows)]
    if let Ok(p) = std::env::var("USERPROFILE") {
        return PathBuf::from(p).join(".tango");
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".tango");
    }
    std::env::temp_dir().join("tango-home")
}

#[cfg(unix)]
pub fn restrict_file_permissions(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
pub fn restrict_file_permissions(path: &Path, _mode: u32) -> std::io::Result<()> {
    crate::win_acl::apply_current_user_only(path)
}

#[cfg(not(any(unix, windows)))]
pub fn restrict_file_permissions(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn restrict_root_permissions(path: &Path) -> std::io::Result<()> {
    restrict_file_permissions(path, 0o700)
}

#[cfg(windows)]
pub fn restrict_root_permissions(path: &Path) -> std::io::Result<()> {
    restrict_file_permissions(path, 0)
}

#[cfg(not(any(unix, windows)))]
pub fn restrict_root_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
