//! A list of workers that only grows, stored so that a growth writes what
//! is new and not the whole list.
//!
//! The list is a file and a few more after it, each with workers it grew
//! by, and a start reads them all. A file that holds no more than twice
//! the workers of the one after it is merged with that one, so each file
//! holds more than twice the next. A list of `n` workers is then in at
//! most about `log2 n` files, and a worker is written again only into a file at
//! least half as large again, so about `log2 n` times in all. The first file
//! keeps its name, so that it still says the list is there; the others are
//! named by their number after it. A crash between a merge's write and
//! its removals leaves a worker in two files, which a start reads as one.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use crate::storage::StoragePath;
use crate::wire;

/// One stored list. See the module documentation.
#[derive(Debug, Default)]
pub(super) struct Grows {
    /// Every worker stored, in the order of the files.
    workers: Vec<WorkerId>,
    /// The files, first to last, each with its number (0 for the first)
    /// and how many of `workers` it holds.
    files: Vec<(u64, usize)>,
    /// The number of the next file.
    next: u64,
}

fn invalid(f: wire::Failure) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, f.message)
}

/// The workers of one file, if there is one.
fn read(file: &StoragePath) -> std::io::Result<Option<Vec<WorkerId>>> {
    match file.read()? {
        Some(bytes) if bytes.is_empty() => Ok(Some(Vec::new())),
        Some(bytes) => wire::from_cbor(&bytes).map_err(invalid).map(Some),
        None => Ok(None),
    }
}

impl Grows {
    /// The list `name` in `root`, whose names are `names`, and the workers
    /// it holds, or `None` if there is no first file. Files after a first
    /// one that is gone are what a removal left, and go.
    pub(super) fn open(
        root: &StoragePath,
        name: &str,
        names: &[String],
    ) -> std::io::Result<(Self, Option<BTreeSet<WorkerId>>)> {
        let prefix = format!("{name}-");
        let mut later: Vec<u64> = (names.iter())
            .filter_map(|n| n.strip_prefix(&prefix)?.parse().ok())
            .filter(|&n| n > 0)
            .collect();
        later.sort_unstable();
        let Some(first) = read(&root.join(name))? else {
            for n in later {
                root.join(format!("{prefix}{n}")).remove()?;
            }
            return Ok((Self::default(), None));
        };
        let mut this = Self {
            files: vec![(0, first.len())],
            workers: first,
            next: later.last().map_or(1, |n| n + 1),
        };
        for n in later {
            let more = read(&root.join(format!("{prefix}{n}")))?.unwrap_or_default();
            this.files.push((n, more.len()));
            this.workers.extend(more);
        }
        let set = this.workers.iter().copied().collect();
        Ok((this, Some(set)))
    }

    /// Writes the list as `workers`, in one first file, and removes the
    /// others.
    pub(super) fn write(
        &mut self,
        root: &StoragePath,
        name: &str,
        workers: Vec<WorkerId>,
    ) -> std::io::Result<()> {
        let bytes = match workers.is_empty() {
            true => Vec::new(),
            false => wire::to_cbor(&workers),
        };
        root.join(name).write(&bytes)?;
        for &(n, _) in &self.files[self.files.len().min(1)..] {
            let _ = root.join(format!("{name}-{n}")).remove();
        }
        *self = Self {
            files: vec![(0, workers.len())],
            workers,
            next: self.next.max(1),
        };
        Ok(())
    }

    /// Stores that the list grew by `new`, which its first file is there
    /// for.
    pub(super) fn add(
        &mut self,
        root: &StoragePath,
        name: &str,
        new: &[WorkerId],
    ) -> std::io::Result<()> {
        if new.is_empty() {
            return Ok(());
        }
        let n = self.next;
        root.join(format!("{name}-{n}"))
            .write(&wire::to_cbor(&new))?;
        self.next += 1;
        self.files.push((n, new.len()));
        self.workers.extend(new);
        // What is new is stored. A merge that fails leaves it in more
        // files, and the next growth merges them.
        while let [.., (a, a_len), (b, b_len)] = self.files[..]
            && a_len <= 2 * b_len
        {
            let len = a_len + b_len;
            let to = self.workers.len() - len..;
            let merged = match a {
                0 => name.to_string(),
                _ => {
                    let m = self.next;
                    format!("{name}-{m}")
                }
            };
            if root
                .join(&merged)
                .write(&wire::to_cbor(&self.workers[to]))
                .is_err()
            {
                break;
            }
            for gone in [a, b].into_iter().filter(|&g| g > 0) {
                let _ = root.join(format!("{name}-{gone}")).remove();
            }
            self.files.truncate(self.files.len() - 2);
            match a {
                0 => self.files.push((0, len)),
                _ => {
                    self.files.push((self.next, len));
                    self.next += 1;
                }
            }
        }
        Ok(())
    }

    /// Removes the list, the first file first, so that a crash leaves
    /// none.
    pub(super) fn remove(&mut self, root: &StoragePath, name: &str) -> std::io::Result<()> {
        root.join(name).remove()?;
        for &(n, _) in &self.files {
            if n > 0 {
                let _ = root.join(format!("{name}-{n}")).remove();
            }
        }
        *self = Self::default();
        Ok(())
    }

    /// How many files the list is in.
    #[cfg(test)]
    pub(super) fn files(&self) -> usize {
        self.files.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> (tempfile::TempDir, StoragePath) {
        let d = tempfile::tempdir().unwrap();
        let p = StoragePath::files(d.path());
        (d, p)
    }

    /// A list that grew one worker at a time is in few files, and a start
    /// reads all of it.
    #[test]
    fn a_list_that_grows_is_in_few_files() {
        let (_d, root) = dir();
        let mut g = Grows::default();
        g.write(&root, "list", vec![1]).unwrap();
        for w in 2..=1000 {
            g.add(&root, "list", &[w]).unwrap();
            assert!(g.files() <= 11, "{} files at {w}", g.files());
        }
        let names = root.open().unwrap();
        assert_eq!(names.len(), g.files());
        let (again, set) = Grows::open(&root, "list", &names).unwrap();
        assert_eq!(set, Some((1..=1000).collect()));
        assert_eq!(again.files(), g.files());
    }

    /// Files after a first one that is gone are left from a removal.
    #[test]
    fn a_list_removed_is_gone_also_after_a_crash() {
        let (_d, root) = dir();
        let mut g = Grows::default();
        g.write(&root, "list", vec![]).unwrap();
        g.add(&root, "list", &[3]).unwrap();
        g.add(&root, "list", &[4, 5]).unwrap();
        let names = root.open().unwrap();
        let (_, set) = Grows::open(&root, "list", &names).unwrap();
        assert_eq!(set, Some(BTreeSet::from([3, 4, 5])));
        // A crash after the first file went.
        root.join("list").remove().unwrap();
        let names = root.open().unwrap();
        let (_, set) = Grows::open(&root, "list", &names).unwrap();
        assert_eq!(set, None);
        assert_eq!(root.open().unwrap(), Vec::<String>::new());
    }
}
