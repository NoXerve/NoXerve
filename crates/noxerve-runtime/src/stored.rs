//! The group that a worker's data directory holds membership of
//! (protocol.md, section 2.5). A start records it once it is in its group,
//! as its founder, by resuming it, or once a worker of the group gave it
//! the list, and again whenever its view of the members changes; a later
//! start reads it before it joins, and resumes that group if nobody can
//! admit it, its record's addresses included, and a start that depends on
//! it waits for it.
//!
//! The record is the file `group` in the data directory: the group's
//! placement seed in hex, so that the group a start resumes places as
//! before and workers admitted to it take it for theirs; then a line for
//! each change: `+`, the worker id of another member in hex, a space and
//! its address, for one that came or moved, and `-` and the worker id for
//! one that left on purpose or that the members' list no longer holds at
//! all. A member that the group convicted stays, so that a partition or
//! a false verdict does not take it out of the record. A start writes it whole
//! as it enters the group, and appends the changes of its members, synced,
//! each time they change; once more was appended than the whole would
//! take, it writes it whole again, so the file stays within about twice
//! the size of its members' addresses. A crash may cut the last line off:
//! a line without its end is no change. A start whose line of starts was
//! passed sets the record aside with the rest of its state
//! ([`crate::incarnation`]), and a worker that leaves its group removes
//! it.

use std::collections::BTreeMap;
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
    /// The other members, by worker id, with their addresses as the start
    /// that wrote it last knew them.
    pub(crate) addresses: BTreeMap<u64, String>,
}

impl Record {
    /// The record whole, as the file holds it.
    pub(crate) fn text(&self) -> String {
        let mut text = format!("{}\n", hex(&self.seed));
        text.push_str(&changes(&BTreeMap::new(), &self.addresses));
        text
    }

    /// The record that the file's `text` holds.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        // A line that a crash cut off is no change.
        let whole = &text[..text.rfind('\n').map_or(0, |end| end + 1)];
        let mut lines = whole.lines();
        let mut record = Self {
            seed: unhex(lines.next()?.trim())?,
            ..Self::default()
        };
        let worker = |w: &str| u64::from_str_radix(w, 16).ok();
        for line in lines {
            match (line.get(..1)?, line.get(1..)?) {
                ("+", rest) => {
                    let (w, addr) = rest.split_once(' ')?;
                    record.addresses.insert(worker(w)?, addr.to_owned());
                }
                ("-", w) => {
                    record.addresses.remove(&worker(w)?);
                }
                _ => return None,
            }
        }
        Some(record)
    }
}

/// The lines that change a record of the members `from` into one of
/// `to`.
pub(crate) fn changes(from: &BTreeMap<u64, String>, to: &BTreeMap<u64, String>) -> String {
    let mut text = String::new();
    for (worker, addr) in to {
        if from.get(worker) != Some(addr) {
            text.push_str(&format!("+{worker:016x} {addr}\n"));
        }
    }
    for worker in from.keys().filter(|w| !to.contains_key(w)) {
        text.push_str(&format!("-{worker:016x}\n"));
    }
    text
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

/// Writes `text`, a whole record's, synced.
pub(crate) fn write(dir: &StoragePath, text: &str) -> std::io::Result<()> {
    dir.join(FILE).write(text.as_bytes())
}

/// Appends `text`, changes of the record, synced.
pub(crate) fn append(dir: &StoragePath, text: &str) -> std::io::Result<()> {
    dir.join(FILE).append(text.as_bytes())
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
        let addrs = |a: &[(u64, &str)]| {
            (a.iter())
                .map(|&(w, a)| (w, a.to_owned()))
                .collect::<BTreeMap<_, _>>()
        };
        let mut record = Record {
            seed: b"org.example".to_vec(),
            addresses: addrs(&[(1, "quic://10.0.0.1:4000"), (2, "quic://10.0.0.2:4000")]),
        };
        write(&dir, &record.text()).unwrap();
        assert_eq!(read(Some(&dir)).unwrap().as_ref(), Some(&record));
        // Changes appended, and one that a crash cut off.
        // One moved, one came and one went.
        let to = addrs(&[(2, "quic://10.0.0.5:4000"), (3, "quic://10.0.0.3:4000")]);
        append(&dir, &changes(&record.addresses, &to)).unwrap();
        append(&dir, "+0000000000000009 quic://10.0.0.9:40").unwrap();
        record.addresses = to;
        assert_eq!(read(Some(&dir)).unwrap(), Some(record));
        let empty = Record::default();
        write(&dir, &empty.text()).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), Some(empty));
        dir.join(FILE).write(b"not hex\n-01\n").unwrap();
        assert!(read(Some(&dir)).is_err());
        remove(&dir).unwrap();
        remove(&dir).unwrap();
        assert_eq!(read(Some(&dir)).unwrap(), None);
    }
}
