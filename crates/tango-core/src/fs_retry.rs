//! rename() that waits out Windows: EPERM/EBUSY/EACCES/ENOTEMPTY while a scanner or a
//! concurrent writer holds the file. A moment, not a verdict: short retries, then the error.
use std::path::Path;
use std::time::Duration;

fn transient(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            e.raw_os_error(),
            Some(1) | Some(13) | Some(16) | Some(39) | Some(66)
        )
    }
    #[cfg(not(unix))]
    {
        e.kind() == std::io::ErrorKind::PermissionDenied
    }
}

pub fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_retry_attempts(from, to, 8)
}

pub fn rename_retry_attempts(from: &Path, to: &Path, attempts: u32) -> std::io::Result<()> {
    let mut i = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if i >= attempts - 1 || !transient(&e) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(10 * (i as u64 + 1)));
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rename_replaces_and_missing_source_errors() {
        let dir = std::env::temp_dir().join("tango-fs-retry-test");
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "y").unwrap();
        rename_retry(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "x");
        assert!(rename_retry(&a, &b).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
