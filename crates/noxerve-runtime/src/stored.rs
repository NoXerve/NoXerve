//! The group that a worker's data directory holds membership of
//! (protocol.md, section 2.5). A start records it once it is in its group,
//! as its founder, by resuming it, or once a worker of the group gave it
//! the list, and again whenever its view of the members changes; a later
//! start reads it before it joins, and resumes that group if nobody can
//! admit it, its record's addresses included, and a start that depends on
//! it waits for it.
//!
//! The record is the file `group` in the data directory, written whole and
//! synced each time: the group's placement seed in hex, so that the group a
//! start resumes places as before and workers admitted to it take it for
//! theirs; how recent the record is, the starts of the group's workers it
//! had heard of; and the addresses of the other members of its view, one
//! a line. A start whose line of starts was passed sets it aside with the
//! rest of its state ([`crate::incarnation`]), and a worker that leaves its
//! group removes it.

use std::io::{Error, ErrorKind};

use crate::hold::hex;
use crate::storage::StoragePath;

/// The file under the data directory that holds the record.
pub(crate) const FILE: &str = "group";

/// A record of the group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Record {
    /// The group's placement seed.
    pub(crate) seed: Vec<u8>,
    /// How recent the record is: the starts of the group's workers that
    /// the start that wrote it had heard of, the sum of their counts.
    pub(crate) recency: u64,
    /// The addresses of the other members, as that start last knew them.
    pub(crate) addresses: Vec<String>,
}

impl Record {
    /// The record as the file holds it.
    pub(crate) fn text(&self) -> String {
        let mut text = format!("{}\n{}\n", hex(&self.seed), self.recency);
        for addr in &self.addresses {
            text.push_str(addr);
            text.push('\n');
        }
        text
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let seed = unhex(lines.next()?.trim())?;
        let recency = lines.next()?.trim().parse().ok()?;
        let addresses = lines
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        Some(Self {
            seed,
            recency,
            addresses,
        })
    }
}

/// The record that `dir` holds, if it holds one.
pub(crate) fn read(dir: Option<&StoragePath>) -> std::io::Result<Option<Record>> {
    let Some(file) = dir.map(|d| d.join(FILE)) else {
        return Ok(None);
    };
    let Some(text) = file.read()? else {
        return Ok(None);
    };
    match std::str::from_utf8(&text).ok().and_then(Record::parse) {
        Some(record) => Ok(Some(record)),
        None => Err(Error::new(
            ErrorKind::InvalidData,
            format!("{}: not a record of a group", file.path().display()),
        )),
    }
}

/// Writes `text`, a record's, synced.
pub(crate) fn write(dir: &StoragePath, text: &str) -> std::io::Result<()> {
    dir.join(FILE).write(text.as_bytes())
}

/// Removes the record, if there is one: a worker that left holds no
/// membership of its group any more. The removal outlives a crash.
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
    fn a_record_reads_back_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let dir = StoragePath::files(dir.path());
        assert_eq!(read(Some(&dir)).unwrap(), None);
        assert_eq!(read(None).unwrap(), None);
        let record = Record {
            seed: b"org.example".to_vec(),
            recency: 12,
            addresses: vec!["quic://10.0.0.1:4000".into(), "quic://10.0.0.2:4000".into()],
        };
        write(&dir, &record.text()).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), Some(record));
        let empty = Record::default();
        write(&dir, &empty.text()).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), Some(empty));
        dir.join(FILE).write(b"not hex\n1\n").unwrap();
        assert!(read(Some(&dir)).is_err());
        remove(&dir).unwrap();
        remove(&dir).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), None);
    }
}
