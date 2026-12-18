//! The worker's incarnation: a number that names one start of its process
//! (protocol.md, section 2.5).
//!
//! With a data directory, the incarnation is one greater than the last one
//! taken there, and it is stored, synced, before the worker uses it, so two
//! starts never share one and later starts have larger ones. Without a data
//! directory, it is a random 64-bit number from the operating system.

use std::io::{Error, ErrorKind};

use noxerve_replication::Incarnation;

use crate::driver::Platform;
use crate::storage::StoragePath;

/// The file under the data directory that holds the last incarnation taken.
const FILE: &str = "incarnation";

/// Takes this start's incarnation.
pub(crate) fn take(
    platform: &dyn Platform,
    data_dir: Option<&StoragePath>,
) -> std::io::Result<Incarnation> {
    let Some(dir) = data_dir else {
        return random(platform);
    };
    let file = dir.join(FILE);
    let invalid = |what| {
        let path = file.path().display();
        Error::new(ErrorKind::InvalidData, format!("{path}: {what}"))
    };
    let last = match file.read()? {
        Some(text) => std::str::from_utf8(&text)
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok())
            .ok_or_else(|| invalid("not an incarnation"))?,
        None => 0,
    };
    let next = last
        .checked_add(1)
        .ok_or_else(|| invalid("no incarnation is left"))?;
    file.write(format!("{next}\n").as_bytes())?;
    Ok(next)
}

/// A random incarnation, from the operating system's secure generator.
fn random(platform: &dyn Platform) -> std::io::Result<Incarnation> {
    let mut bytes = [0; 8];
    platform.random(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::OsPlatform;

    #[test]
    fn each_start_takes_one_more_than_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let taken: Vec<_> = (0..3)
            .map(|_| take(&OsPlatform, Some(&StoragePath::files(dir.path()))).unwrap())
            .collect();
        assert_eq!(taken, [1, 2, 3]);
        let stored = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(stored.trim(), "3");
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "three").unwrap();
        assert_eq!(
            take(&OsPlatform, Some(&StoragePath::files(dir.path())))
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn without_a_directory_starts_differ() {
        assert_ne!(
            take(&OsPlatform, None).unwrap(),
            take(&OsPlatform, None).unwrap()
        );
    }
}
