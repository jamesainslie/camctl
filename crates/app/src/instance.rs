//! One camctl at a time. Two copies (an installed one and a fresh build,
//! say) would show two menu bar icons, both drive the camera, and fight
//! over it. macOS only stops a second launch of the same bundle path, so
//! this holds an advisory lock for the life of the process; the kernel
//! drops it when the process exits, crashed or not.
//!
//! A second launch asks the running one to show its preview, then quits.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

/// Held while this process is the one camctl.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Where the lock lives: `~/Library/Application Support/camctl`.
pub fn default_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/camctl/instance.lock"))
}

/// Take the lock at `path`. `Ok(None)` when another process holds it.
pub fn acquire(path: &Path) -> io::Result<Option<InstanceLock>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // An exclusive advisory lock (flock on macOS), released when `file`
    // closes, so also when the process dies.
    Ok(lock_taken(file.try_lock())?.then_some(InstanceLock { _file: file }))
}

/// Whether a lock attempt took the lock: `false` when another process
/// holds it, and an error when locking failed outright.
fn lock_taken(attempt: Result<(), TryLockError>) -> io::Result<bool> {
    match attempt {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::TryLockError;
    use std::io;

    use super::{acquire, lock_taken};

    #[test]
    fn only_one_holder_at_a_time() {
        let dir = std::env::temp_dir().join(format!("camctl-instance-{}", std::process::id()));
        let path = dir.join("instance.lock");
        let first = acquire(&path).unwrap();
        assert!(first.is_some(), "the first launch gets the lock");
        assert!(
            acquire(&path).unwrap().is_none(),
            "a second launch does not"
        );
        drop(first);
        assert!(
            acquire(&path).unwrap().is_some(),
            "free again once released"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lock_path_that_cannot_be_created_is_an_error_not_another_holder() {
        // This fails creating the folder, before any lock is tried: the
        // lock's own outcomes are covered by the tests below.
        let dir = std::env::temp_dir().join(format!("camctl-instance-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A plain file where the lock's directory should be.
        let blocker = dir.join("not-a-dir");
        std::fs::write(&blocker, b"").unwrap();
        assert!(acquire(&blocker.join("instance.lock")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lock_taken_is_held() {
        assert!(lock_taken(Ok(())).unwrap());
    }

    #[test]
    fn a_lock_held_elsewhere_is_another_holder_not_an_error() {
        assert!(!lock_taken(Err(TryLockError::WouldBlock)).unwrap());
    }

    #[test]
    fn a_lock_that_fails_is_an_error_not_another_holder() {
        let error = lock_taken(Err(TryLockError::Error(io::Error::other("no locks here"))))
            .expect_err("a failed lock is an error");
        assert_eq!(error.to_string(), "no locks here");
    }
}
