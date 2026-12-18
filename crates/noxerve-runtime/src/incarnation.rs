//! The worker's incarnation: a number that names one start of its process
//! (protocol.md, section 2.5), and the newest one known of every other
//! worker.
//!
//! With the state of an earlier start, the incarnation is one greater than
//! the last one stored there. A start without it draws one, at least 1 and
//! at most 2³², and jumps above every earlier one that the group knows: a
//! worker that hears of a start older than one it knows refuses it, and
//! says which it knows ([`RefusedReason::Superseded`](crate::RefusedReason)).
//! The jump is random, so a start that nobody heard remembers is passed or
//! missed, but not met. Either way it is stored, synced, before the worker
//! uses it.

use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::sync::Mutex;

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;

use crate::driver::Platform;
use crate::storage::StoragePath;

/// The file under the data directory that holds the last incarnation taken.
const FILE: &str = "incarnation";

/// The file under the data directory that holds [`Starts`].
const STARTS: &str = "starts";

/// The incarnation this start takes.
pub(crate) struct Taken {
    incarnation: Incarnation,
    /// The incarnation of the start whose state the data directory holds.
    earlier: Option<Incarnation>,
    file: Option<StoragePath>,
}

/// Takes this start's incarnation, as far as its data directory knows.
pub(crate) fn take(
    platform: &dyn Platform,
    data_dir: Option<&StoragePath>,
) -> std::io::Result<Taken> {
    let file = data_dir.map(|d| d.join(FILE));
    let earlier = match &file {
        Some(file) => last(file)?,
        None => None,
    };
    let mut taken = Taken {
        incarnation: 0,
        earlier,
        file,
    };
    let jump = match earlier {
        Some(_) => 1,
        None => jump(platform)?,
    };
    taken.store(earlier.unwrap_or(0), jump)?;
    Ok(taken)
}

impl Taken {
    /// The incarnation.
    pub(crate) fn get(&self) -> Incarnation {
        self.incarnation
    }

    /// Takes one above `known`, an incarnation of this worker that another
    /// worker knows. Fails if this start has the state of an earlier one:
    /// that start was not the last, so the state is an old copy, and what
    /// the worker promised since is not in it.
    pub(crate) fn raise(
        &mut self,
        platform: &dyn Platform,
        known: Incarnation,
    ) -> std::io::Result<()> {
        if known < self.incarnation {
            return Ok(());
        }
        if let Some(earlier) = self.earlier {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!(
                    "the data directory holds the state of start {earlier} of this worker, \
                     and the group knows start {known}: the directory is an old copy. Start \
                     the worker with an empty one, as a worker that lost its state"
                ),
            ));
        }
        self.store(known, jump(platform)?)
    }

    fn store(&mut self, above: Incarnation, jump: u64) -> std::io::Result<()> {
        let next = above.checked_add(jump).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidData,
                format!("no incarnation is left above {above}"),
            )
        })?;
        if let Some(file) = &self.file {
            write(file, next)?;
        }
        self.incarnation = next;
        Ok(())
    }
}

fn write(file: &StoragePath, incarnation: Incarnation) -> std::io::Result<()> {
    file.write(format!("{incarnation}\n").as_bytes())
}

fn invalid(file: &StoragePath, what: &str) -> Error {
    let path = file.path().display();
    Error::new(ErrorKind::InvalidData, format!("{path}: {what}"))
}

/// The last incarnation stored in `file`.
fn last(file: &StoragePath) -> std::io::Result<Option<Incarnation>> {
    let Some(text) = file.read()? else {
        return Ok(None);
    };
    let last = std::str::from_utf8(&text)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(|| invalid(file, "not an incarnation"))?;
    Ok(Some(last))
}

/// How far above what it knows a start without state begins: 1 to 2³², from
/// the operating system's secure generator.
fn jump(platform: &dyn Platform) -> std::io::Result<u64> {
    let mut bytes = [0; 4];
    platform.random(&mut bytes)?;
    Ok(u64::from(u32::from_be_bytes(bytes)) + 1)
}

/// The newest incarnation known of every other worker. It only grows, and
/// outlives a restart with a data directory.
#[derive(Default)]
pub(crate) struct Starts {
    known: Mutex<BTreeMap<WorkerId, Incarnation>>,
    /// Held while the file is written, so that an older map is never
    /// written over a newer one.
    file: Option<Mutex<StoragePath>>,
    /// The file of this worker's own incarnation.
    own: Option<StoragePath>,
}

impl Starts {
    /// What an earlier start of this worker knew, as `data_dir` has it.
    pub(crate) fn open(data_dir: Option<&StoragePath>) -> std::io::Result<Self> {
        let Some(dir) = data_dir else {
            return Ok(Self::default());
        };
        let file = dir.join(STARTS);
        let known = match file.read()? {
            Some(text) => std::str::from_utf8(&text)
                .ok()
                .and_then(|t| {
                    let line = |l: &str| {
                        let (w, i) = l.split_once(' ')?;
                        Some((w.parse().ok()?, i.parse().ok()?))
                    };
                    t.lines().map(line).collect()
                })
                .ok_or_else(|| invalid(&file, "not a list of workers and incarnations"))?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            known: Mutex::new(known),
            file: Some(Mutex::new(file)),
            own: Some(dir.join(FILE)),
        })
    }

    /// Takes in that `worker` started as `incarnation`, and returns whether
    /// that is news, which [`store`](Self::store) then stores. Fails with
    /// the newest one known if that is a later one.
    pub(crate) fn hear(
        &self,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Result<bool, Incarnation> {
        let mut known = self.known.lock().expect("starts lock");
        let newest = known.entry(worker).or_insert(0);
        if *newest > incarnation {
            return Err(*newest);
        }
        let news = *newest < incarnation;
        *newest = incarnation;
        Ok(news)
    }

    /// Writes what is known now to the data directory, if there is one. It
    /// blocks its thread.
    pub(crate) fn store(&self) -> std::io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let file = file.lock().expect("starts file lock");
        let text: String = {
            let known = self.known.lock().expect("starts lock");
            known.iter().map(|(w, i)| format!("{w} {i}\n")).collect()
        };
        file.write(text.as_bytes())
    }

    /// Stores that another worker knows the start `known` of this worker,
    /// for the next start to take a greater incarnation. It blocks its
    /// thread.
    pub(crate) fn passed(&self, known: Incarnation) -> std::io::Result<()> {
        let Some(file) = &self.own else {
            return Ok(());
        };
        if last(file)?.is_none_or(|l| l < known) {
            write(file, known)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::OsPlatform;

    fn start(dir: &std::path::Path) -> std::io::Result<Taken> {
        take(&OsPlatform, Some(&StoragePath::files(dir)))
    }

    #[test]
    fn each_start_takes_one_more_than_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let first = start(dir.path()).unwrap().get();
        assert!((1..=1 << 32).contains(&first));
        assert_eq!(start(dir.path()).unwrap().get(), first + 1);
        assert_eq!(start(dir.path()).unwrap().get(), first + 2);
        let stored = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(stored.trim(), (first + 2).to_string());
    }

    /// A start without state takes one above what the group knows, stored
    /// before it is used.
    #[test]
    fn a_start_without_state_passes_the_starts_the_group_knows() {
        let dir = tempfile::tempdir().unwrap();
        let mut taken = start(dir.path()).unwrap();
        let known = taken.get() + 700;
        taken.raise(&OsPlatform, known).unwrap();
        assert!(taken.get() > known);
        taken.raise(&OsPlatform, known).unwrap();
        assert_eq!(start(dir.path()).unwrap().get(), taken.get() + 1);

        let mut nowhere = take(&OsPlatform, None).unwrap();
        nowhere.raise(&OsPlatform, 1 << 40).unwrap();
        assert!(nowhere.get() > 1 << 40);
        assert!(nowhere.raise(&OsPlatform, u64::MAX).is_err());
    }

    /// State of a start that the group knows was not the last is refused.
    #[test]
    fn an_old_copy_of_the_state_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        start(dir.path()).unwrap();
        let mut copy = start(dir.path()).unwrap();
        let known = copy.get() - 1;
        copy.raise(&OsPlatform, known).unwrap();
        let known = copy.get() + 3;
        assert!(copy.raise(&OsPlatform, known).is_err());

        // One that stored that it was passed starts above it.
        let starts = Starts::open(Some(&StoragePath::files(dir.path()))).unwrap();
        starts.passed(known).unwrap();
        starts.passed(1).unwrap();
        assert_eq!(start(dir.path()).unwrap().get(), known + 1);
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for file in [FILE, STARTS] {
            std::fs::write(dir.path().join(file), "three").unwrap();
        }
        let invalid = ErrorKind::InvalidData;
        assert_eq!(start(dir.path()).err().unwrap().kind(), invalid);
        let starts = Starts::open(Some(&StoragePath::files(dir.path())));
        assert_eq!(starts.err().unwrap().kind(), invalid);
    }

    #[test]
    fn without_a_directory_starts_differ() {
        let one = || take(&OsPlatform, None).unwrap().get();
        assert!(one() != one() || one() != one());
    }

    #[test]
    fn the_newest_start_of_a_worker_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Starts::open(Some(&StoragePath::files(dir.path()))).unwrap();
        let starts = open();
        assert_eq!(starts.hear(1, 5), Ok(true));
        assert_eq!(starts.hear(1, 5), Ok(false));
        assert_eq!(starts.hear(1, 4), Err(5));
        assert_eq!(starts.hear(2, 9), Ok(true));
        starts.store().unwrap();
        let again = open();
        assert_eq!(again.hear(1, 4), Err(5));
        assert_eq!(again.hear(2, 9), Ok(false));
    }
}
