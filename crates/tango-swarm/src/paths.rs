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

    pub fn resolve(explicit: Option<&Path>, home_override: Option<&Path>) -> Self {
        if let Some(p) = explicit {
            return Self::at(p);
        }
        Self::from_env_or_home(home_override)
    }

    pub fn from_env_or_home(home_override: Option<&Path>) -> Self {
        if let Ok(p) = std::env::var("TANGO_SWARM_HOME") {
            if !p.is_empty() {
                return Self::at(p);
            }
        }
        let home = home_override
            .map(|p| p.to_path_buf())
            .unwrap_or_else(tango_home);
        Self::at(home.join("swarm"))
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
        #[cfg(unix)]
        {
            let p = self.default_socket();
            if p.as_os_str().len() <= 100 {
                return Endpoint::Unix(p);
            }
            let canon = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
            let h = hex(&Sha256::digest(canon.to_string_lossy().as_bytes()));
            Endpoint::Unix(PathBuf::from(format!(
                "/tmp/tango-swarm-{}-{}.sock",
                unsafe { libc::getuid() },
                &h[..12]
            )))
        }
        #[cfg(windows)]
        {
            let canon = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
            let h = hex(&Sha256::digest(canon.to_string_lossy().as_bytes()));
            Endpoint::NamedPipe(format!(r"\\.\pipe\tango-swarm-{}", &h[..16]))
        }
        #[cfg(not(any(unix, windows)))]
        {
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
            self.objects_dir().join("tmp"),
            self.backups_dir(),
            self.restore_dir(),
            self.path.join("logs"),
        ] {
            std::fs::create_dir_all(&p)?;
        }
        restrict_root_permissions(&self.path)?;
        Ok(())
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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

#[cfg(unix)]
pub fn restrict_root_permissions(path: &Path) -> std::io::Result<()> {
    restrict_file_permissions(path, 0o700)
}

#[cfg(windows)]
pub fn restrict_root_permissions(_path: &Path) -> std::io::Result<()> {
    // Replaced by the current-user-only ACL helper in Task 5 before M0 acceptance.
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn restrict_root_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
