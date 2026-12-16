//! The worker's incarnation: a number that names one start of its process
//! (protocol.md, section 2.5).
//!
//! With a data directory, the incarnation is one greater than the last one
//! taken there, and it is stored, synced, before the worker uses it, so two
//! starts never share one and later starts have larger ones. Without a data
//! directory, it is a random 64-bit number from the operating system.

use std::io::{Error, ErrorKind};
use std::path::Path;

use noxerve_replication::Incarnation;

/// The file under the data directory that holds the last incarnation taken.
const FILE: &str = "incarnation";

/// Takes this start's incarnation.
pub(crate) fn take(data_dir: Option<&Path>) -> std::io::Result<Incarnation> {
    let Some(dir) = data_dir else {
        return random();
    };
    let path = dir.join(FILE);
    let last = match std::fs::read_to_string(&path) {
        Ok(text) => text.trim().parse::<u64>().map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                format!("{}: not an incarnation", path.display()),
            )
        })?,
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let next = last.checked_add(1).ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidData,
            format!("{}: no incarnation is left", path.display()),
        )
    })?;
    crate::lease::write_atomic(&path, format!("{next}\n").as_bytes())?;
    Ok(next)
}

/// A random incarnation, from the operating system's secure generator.
fn random() -> std::io::Result<Incarnation> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 8];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::other("the operating system gave no random bytes"))?;
    Ok(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_start_takes_one_more_than_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let taken: Vec<_> = (0..3).map(|_| take(Some(dir.path())).unwrap()).collect();
        assert_eq!(taken, [1, 2, 3]);
        let stored = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(stored.trim(), "3");
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "three").unwrap();
        assert_eq!(
            take(Some(dir.path())).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn without_a_directory_starts_differ() {
        assert_ne!(take(None).unwrap(), take(None).unwrap());
    }
}
