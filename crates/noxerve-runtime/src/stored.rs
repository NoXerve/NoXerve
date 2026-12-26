//! The group that a worker's data directory holds membership of
//! (protocol.md, section 2.5). A start records it once it is in its group,
//! as its founder, by resuming it, or once a worker of the group gave it
//! the list; a later start reads it before it joins, and resumes that group
//! if nobody can admit it and a start that depends on it waits for it.
//!
//! The record is the file `group` in the data directory: the group's
//! placement seed in hex, so that the group a start resumes places as
//! before, and workers admitted to it take the resumed group for theirs. A
//! start whose line of starts was passed sets it aside with the rest of its
//! state ([`crate::incarnation`]), and a worker that leaves its group
//! removes it.

use std::io::{Error, ErrorKind};

use crate::hold::hex;
use crate::storage::StoragePath;

/// The file under the data directory that holds the record.
pub(crate) const FILE: &str = "group";

/// The seed of the group that `dir` holds membership of, if it does.
pub(crate) fn read(dir: Option<&StoragePath>) -> std::io::Result<Option<Vec<u8>>> {
    let Some(file) = dir.map(|d| d.join(FILE)) else {
        return Ok(None);
    };
    let Some(text) = file.read()? else {
        return Ok(None);
    };
    let seed = std::str::from_utf8(&text)
        .ok()
        .and_then(|t| unhex(t.trim()));
    match seed {
        Some(seed) => Ok(Some(seed)),
        None => Err(Error::new(
            ErrorKind::InvalidData,
            format!("{}: not a group's seed", file.path().display()),
        )),
    }
}

/// Records, synced, that this start is in the group whose seed is `seed`.
pub(crate) fn write(dir: &StoragePath, seed: &[u8]) -> std::io::Result<()> {
    dir.join(FILE).write(format!("{}\n", hex(seed)).as_bytes())
}

/// Removes the record, if there is one: a worker that left holds no
/// membership of its group any more.
pub(crate) fn remove(dir: &StoragePath) -> std::io::Result<()> {
    let file = dir.join(FILE);
    match file.read()? {
        Some(_) => file.remove(),
        None => Ok(()),
    }
}

/// The bytes that `text` names in hex, as [`hex`] writes them.
fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back_as_the_seed_it_was_written_with() {
        let dir = tempfile::tempdir().unwrap();
        let dir = StoragePath::files(dir.path());
        assert_eq!(read(Some(&dir)).unwrap(), None);
        assert_eq!(read(None).unwrap(), None);
        write(&dir, b"org.example").unwrap();
        assert_eq!(
            read(Some(&dir)).unwrap().as_deref(),
            Some(&b"org.example"[..])
        );
        write(&dir, b"").unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), Some(Vec::new()));
        dir.join(FILE).write(b"not hex").unwrap();
        assert!(read(Some(&dir)).is_err());
        remove(&dir).unwrap();
        remove(&dir).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), None);
    }
}
