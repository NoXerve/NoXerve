//! The commitments a key holder has signed with, kept on disk beside its
//! share, so that nonces that come back are never used for a second
//! signature: two signature shares under one pair of nonces give the share
//! away. Nonces come back when a crash undoes the removal of their file, or
//! when a backup or a snapshot restores it.
//!
//! The log of the share `<share>` is the file `<share>.used`, mode `0600`:
//! one line per commitment, the hex of the commitment's BLAKE3 hash.
//! `sign` adds the line and syncs the log to disk before it removes the
//! nonces, and signs only after both are durable. A line cut short by a
//! crash is ignored: nothing was signed after it.
//!
//! The log protects only as long as it is not rolled back too: restoring a
//! share's directory together with its log from a backup can bring back
//! nonces and forget that they were used.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::Error;

/// The log of the share at `share`: `<share>.used`.
pub(crate) fn log_of(share: &Path) -> PathBuf {
    let mut name = share.as_os_str().to_owned();
    name.push(".used");
    PathBuf::from(name)
}

/// Records in the log of `share` that the nonces of `commitment` are used,
/// and makes the record durable. Refuses nonces whose commitment the log
/// holds already.
pub(crate) fn use_once(share: &Path, commitment: &[u8]) -> Result<(), Error> {
    let path = log_of(share);
    let failed = |e: std::io::Error| format!("the log of used nonces {}: {e}", path.display());
    let new = !path.exists();
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut log = options.open(&path).map_err(failed)?;
    let mut text = String::new();
    log.read_to_string(&mut text).map_err(failed)?;
    let entry = blake3::hash(commitment).to_hex();
    let seen = text.lines().any(|line| line == entry.as_str());
    if seen {
        return Err(format!(
            "these nonces were used for a signature already ({} lists their \
             commitment): they may have come back from a crash or a backup. \
             Signing with them again would give the share away; run `commit` \
             for fresh nonces",
            path.display()
        )
        .into());
    }
    log.seek(SeekFrom::End(0)).map_err(failed)?;
    let mut line = String::new();
    if !text.is_empty() && !text.ends_with('\n') {
        // The rest of a line that a crash cut short.
        line.push('\n');
    }
    line.push_str(entry.as_str());
    line.push('\n');
    log.write_all(line.as_bytes()).map_err(failed)?;
    log.sync_all().map_err(failed)?;
    if new {
        sync_dir(&path)?;
    }
    Ok(())
}

/// Removes the nonces file at `nonces`, and makes the removal durable.
pub(crate) fn remove_nonces(nonces: &Path) -> Result<(), Error> {
    std::fs::remove_file(nonces)
        .map_err(|e| format!("removing the nonces {}: {e}", nonces.display()))?;
    sync_dir(nonces)
}

/// Syncs the directory that holds `file` to disk, so that a file created
/// or removed there stays so after a crash.
fn sync_dir(file: &Path) -> Result<(), Error> {
    let dir = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let failed = |e: std::io::Error| format!("syncing the directory {}: {e}", dir.display());
    open_dir(dir).and_then(|d| d.sync_all()).map_err(failed)?;
    Ok(())
}

#[cfg(unix)]
fn open_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(dir)
}

/// A directory opens on Windows only with `FILE_FLAG_BACKUP_SEMANTICS`, and
/// syncs only with write access.
#[cfg(windows)]
fn open_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
}
