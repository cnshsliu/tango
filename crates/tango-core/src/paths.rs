//! Everything user-specific lives under the tango home (override with TANGO_HOME).
//! A leaf module on purpose: config, adapters and env-file all need it and none may import config.
use std::path::PathBuf;

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn tango_dir() -> PathBuf {
    match std::env::var_os("TANGO_HOME") {
        Some(d) => PathBuf::from(d),
        None => home_dir().join(".tango"),
    }
}

pub fn sessions_dir() -> PathBuf {
    tango_dir().join("sessions")
}

pub fn skills_dir() -> PathBuf {
    tango_dir().join("skills")
}

pub fn env_file_path() -> PathBuf {
    tango_dir().join("env")
}

/// Models served by local inference services, written by the local-models skill and read by
/// the model loader on every load (never merged into models.json).
pub fn local_models_path() -> PathBuf {
    tango_dir().join("local-models.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tango_home_override_wins() {
        let _guard = crate::ENV_MUTEX.lock().unwrap();
        let prev = std::env::var_os("TANGO_HOME");
        std::env::set_var("TANGO_HOME", "/tmp/tango-paths-test");
        assert_eq!(tango_dir(), PathBuf::from("/tmp/tango-paths-test"));
        assert_eq!(
            sessions_dir(),
            PathBuf::from("/tmp/tango-paths-test/sessions")
        );
        match prev {
            Some(v) => std::env::set_var("TANGO_HOME", v),
            None => std::env::remove_var("TANGO_HOME"),
        }
    }
}
