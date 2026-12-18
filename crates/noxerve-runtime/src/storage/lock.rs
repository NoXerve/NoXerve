//! The operating system's lock on a file: how a start of a worker keeps
//! its peer key and its data directory from a start in another process
//! ([`Storage::lock`](super::Storage::lock)).

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

use super::Lock;

/// A locked file. The system ends the lock when the process dies, however
/// it dies.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        // On Unix a process that the program is just starting has the open
        // file too, until it runs its own program: the lock must not last
        // as long as that.
        let _ = self.0.unlock();
    }
}

/// Locks the file at `path`, which is made if there is none; `None` while
/// another start has it.
pub(super) fn lock(path: &Path) -> Result<Option<Lock>> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    // No process started later inherits it: the standard library opens
    // every file so.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // A key is written into the file that is made here: no other account
    // may ever have had it open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = match options.open(path) {
        // A key that the worker may only read can be locked all the same.
        Err(e) if refuses_writes(&e) => File::open(path).map_err(|_| e)?,
        other => other?,
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(Box::new(Locked(file)))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(Error::new(
            e.kind(),
            format!(
                "{} cannot be locked, so nothing would keep the worker from running twice; \
                 use a file system that has locks: {e}",
                path.display()
            ),
        )),
    }
}

fn refuses_writes(e: &Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
    )
}

/// The file to lock for the peer key at `key`: the key itself.
#[cfg(not(windows))]
pub(crate) fn of_key(key: &Path) -> PathBuf {
    key.to_path_buf()
}

/// The file to lock for the peer key at `key`: one beside it, as Windows
/// lets nobody else read a locked file.
#[cfg(windows)]
pub(crate) fn of_key(key: &Path) -> PathBuf {
    let key = std::fs::canonicalize(key).unwrap_or_else(|_| key.to_path_buf());
    let mut name = key.into_os_string();
    name.push(".lock");
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_locked_until_its_lock_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/lock");
        let first = lock(&path).unwrap();
        assert!(first.is_some());
        assert!(lock(&path).unwrap().is_none());
        assert!(lock(&dir.path().join("a/other")).unwrap().is_some());
        drop(first);
        assert!(lock(&path).unwrap().is_some());
    }

    #[test]
    fn a_locked_key_can_still_be_read_and_keeps_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key");
        std::fs::write(&key, b"secret").unwrap();
        let held = lock(&of_key(&key)).unwrap();
        assert!(held.is_some());
        assert_eq!(std::fs::read(&key).unwrap(), b"secret");
        assert!(lock(&of_key(&key)).unwrap().is_none());
    }

    /// The file is private from the start, not once something is in it.
    #[cfg(unix)]
    #[test]
    fn a_file_made_to_be_locked_is_for_this_account_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/key");
        let _held = lock(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A key that is mounted read-only.
    #[cfg(unix)]
    #[test]
    fn a_file_that_may_only_be_read_is_locked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key");
        std::fs::write(&key, b"secret").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).unwrap();
        let held = lock(&key).unwrap();
        assert!(held.is_some());
        assert!(lock(&key).unwrap().is_none());
    }
}
