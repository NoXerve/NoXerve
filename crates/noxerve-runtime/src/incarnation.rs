//! The worker's incarnation: a number that names one start of its process
//! (protocol.md, section 2.5), and the newest one known of every other
//! worker.
//!
//! Its upper 32 bits count the starts of the worker, as far as it knows: one
//! more than the last start that its data directory or a worker it joins
//! through names. The lower 32 are drawn, so that two starts with the same
//! count, each begun without knowing of the other, are still two. Of two
//! starts, the one with the larger count **passes** the other, and of two
//! with the same count each passes the other ([`passes`]): both cannot go on
//! from the state of the start before them. A worker that hears of a start
//! that one it knows passes refuses it, and says which it knows
//! ([`RefusedReason::Superseded`](crate::RefusedReason)). An incarnation is
//! stored, synced, before the worker uses it.
//!
//! **A start that was passed.** A worker that hears of a later start of its
//! own, as it joins or while it runs, holds the state of a line of starts
//! that another passed: what the worker promised since is not in it. So the
//! state is set aside, under `passed/` in the data directory, and the
//! worker goes on as one that lost its state, past the start it heard of.
//! One that joins does so at once. One that runs marks its directory, so
//! that the next start does it, and ends.

use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;

use crate::driver::Platform;
use crate::storage::StoragePath;

/// The file under the data directory that holds the last incarnation taken.
const FILE: &str = "incarnation";

/// The file under the data directory that holds [`KnownStarts`].
const STARTS: &str = "starts";

/// What follows the incarnation in its file while the directory may hold
/// the state of a line of starts that was passed.
const PASSED: &str = " passed";

/// The directory under the data directory that such state is moved to.
const ASIDE: &str = "passed";

/// The directories under the data directory that hold a start's state.
const STATE: [&str; 4] = ["registers", "holds", "leases", "blobs"];

/// The incarnation this start takes.
pub(crate) struct Taken {
    incarnation: Incarnation,
    /// Another start of this worker passed the one before, whose state, if
    /// there was any, was set aside.
    passed: bool,
    dir: Option<StoragePath>,
}

/// Takes this start's incarnation, as far as its data directory knows.
pub(crate) fn take(
    platform: &dyn Platform,
    data_dir: Option<&StoragePath>,
) -> std::io::Result<Taken> {
    let last = match data_dir {
        Some(dir) => last(&dir.join(FILE))?,
        None => None,
    };
    let mut taken = Taken {
        incarnation: 0,
        passed: false,
        dir: data_dir.cloned(),
    };
    match last {
        Some(Last {
            incarnation,
            passed: true,
        }) => taken.pass(platform, incarnation)?,
        Some(Last { incarnation, .. }) => taken.next(platform, incarnation)?,
        None => taken.next(platform, 0)?,
    }
    Ok(taken)
}

impl Taken {
    /// The incarnation.
    pub(crate) fn get(&self) -> Incarnation {
        self.incarnation
    }

    /// Whether the worker lost the state it had, if any: another start of it
    /// passed the one before.
    pub(crate) fn is_passed(&self) -> bool {
        self.passed
    }

    /// Takes the next incarnation after `known`, a start of this worker that
    /// another worker knows, if that passes this one. Whatever state the
    /// directory holds is set aside: what the worker promised since is not
    /// in it.
    pub(crate) fn raise(
        &mut self,
        platform: &dyn Platform,
        known: Incarnation,
    ) -> std::io::Result<()> {
        match passes(known, self.incarnation) {
            true => self.pass(platform, known),
            false => Ok(()),
        }
    }

    /// Goes on past `known` without the state in the directory, as a worker
    /// that lost it. The directory stays marked until
    /// [`settle`](Self::settle).
    fn pass(&mut self, platform: &dyn Platform, known: Incarnation) -> std::io::Result<()> {
        self.passed = true;
        if let Some(dir) = &self.dir {
            write(dir, known, true)?;
            set_aside(dir, known)?;
        }
        self.next(platform, known)
    }

    /// Ends the mark of a line of starts that was passed, once the directory
    /// says otherwise that the worker lost its state. A start that stops
    /// before this leaves the mark, and the next one sets aside whatever is
    /// there again.
    pub(crate) fn settle(&self) -> std::io::Result<()> {
        match &self.dir {
            Some(dir) if self.passed => write(dir, self.incarnation, false),
            _ => Ok(()),
        }
    }

    /// Takes the next incarnation after `last`, 0 for none.
    fn next(&mut self, platform: &dyn Platform, last: Incarnation) -> std::io::Result<()> {
        let count = u32::try_from(count(last) + 1).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                format!("no incarnation is left after {last}"),
            )
        })?;
        let mut drawn = [0; 4];
        platform.random(&mut drawn)?;
        let next = (u64::from(count) << 32) | u64::from(u32::from_be_bytes(drawn));
        if let Some(dir) = &self.dir {
            write(dir, next, self.passed)?;
        }
        self.incarnation = next;
        Ok(())
    }
}

/// How many starts the incarnation counts, itself included.
fn count(incarnation: Incarnation) -> u64 {
    incarnation >> 32
}

/// Whether the start `later` of a worker is shown to come after its start
/// `earlier`: it counts more starts.
pub(crate) fn succeeds(later: Incarnation, earlier: Incarnation) -> bool {
    count(later) > count(earlier)
}

/// Whether two starts of a worker count as many starts, and are not the
/// same one: neither is shown to come after the other, and each passes it.
pub(crate) fn ties(a: Incarnation, b: Incarnation) -> bool {
    a != b && count(a) == count(b)
}

/// Whether the start `known` passes `other`, a start of the same worker: it
/// is another one, and began as late or later, so `other` cannot have the
/// last state of the worker, or not alone.
pub(crate) fn passes(known: Incarnation, other: Incarnation) -> bool {
    known != other && count(known) >= count(other)
}

/// Moves the state in `dir` away, under the name of the start `known` that
/// passed it, or the next name that is free.
fn set_aside(dir: &StoragePath, known: Incarnation) -> std::io::Result<()> {
    let names = |at: &StoragePath| at.open();
    let mut aside = dir.join(ASIDE).join(known.to_string());
    let mut more = 1;
    while !names(&aside)?.is_empty() {
        more += 1;
        aside = dir.join(ASIDE).join(format!("{known}.{more}"));
    }
    for name in STATE {
        if !names(&dir.join(name))?.is_empty() {
            dir.join(name).rename(&aside.join(name))?;
        }
    }
    // And the group it was in: it holds no membership of it any more.
    let group = dir.join(crate::stored::FILE);
    if group.read()?.is_some() {
        group.rename(&aside.join(crate::stored::FILE))?;
    }
    Ok(())
}

fn write(dir: &StoragePath, incarnation: Incarnation, passed: bool) -> std::io::Result<()> {
    let passed = if passed { PASSED } else { "" };
    let text = format!("{incarnation}{passed}\n");
    dir.join(FILE).write(text.as_bytes())
}

fn invalid(file: &StoragePath, what: &str) -> Error {
    let path = file.path().display();
    Error::new(ErrorKind::InvalidData, format!("{path}: {what}"))
}

/// What a data directory says of the starts before.
struct Last {
    /// The last incarnation taken, or heard of.
    incarnation: Incarnation,
    /// The state in the directory is of a line of starts that was passed.
    passed: bool,
}

/// The last incarnation stored in `file`.
fn last(file: &StoragePath) -> std::io::Result<Option<Last>> {
    let Some(text) = file.read()? else {
        return Ok(None);
    };
    let last = std::str::from_utf8(&text).ok().and_then(|t| {
        let t = t.trim();
        let number = t.strip_suffix(PASSED);
        Some(Last {
            incarnation: number.unwrap_or(t).parse().ok()?,
            passed: number.is_some(),
        })
    });
    last.map(Some)
        .ok_or_else(|| invalid(file, "not an incarnation"))
}

/// What is known of another worker's starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Known {
    /// The newest start heard of.
    newest: Incarnation,
    /// The newest one heard of before that; 0 for none.
    before: Incarnation,
}

/// The newest incarnation known of every other worker. It only grows, and
/// outlives a restart with a data directory.
#[derive(Default)]
pub(crate) struct KnownStarts {
    heard: Mutex<Heard>,
    dir: Option<StoragePath>,
    faults: Mutex<Faults>,
}

/// Who hears of a write that failed: nobody until the mesh runs, and the
/// failures before that wait for it.
#[derive(Default)]
struct Faults {
    to: Option<Arc<dyn Fn(String) + Send + Sync>>,
    waiting: Vec<String>,
}

/// What was heard, and how much of it is in the file. All of it changes
/// under one lock, so that no news falls between two writes.
#[derive(Default)]
struct Heard {
    known: BTreeMap<WorkerId, Known>,
    /// There is news that no write has taken yet.
    unwritten: bool,
    /// A write is under way, or about to begin. It goes on until it has
    /// taken all news.
    writing: bool,
}

impl KnownStarts {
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
                        let mut numbers = l.split(' ').map(|n| n.parse().ok());
                        let mut next = || numbers.next()?;
                        let (worker, newest, before) = (next()?, next()?, next()?);
                        Some((worker, Known { newest, before }))
                    };
                    t.lines().map(line).collect()
                })
                .ok_or_else(|| invalid(&file, "not a list of workers and incarnations"))?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            heard: Mutex::new(Heard {
                known,
                ..Heard::default()
            }),
            dir: Some(dir.clone()),
            faults: Mutex::default(),
        })
    }

    /// Takes in that `worker` started as `incarnation`, and returns whether
    /// the caller is to call [`store`](Self::store): not if it is no news,
    /// nor while a write is under way, which takes this too before it ends.
    /// Fails with the newest one known if that passes it.
    pub(crate) fn hear(
        &self,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Result<bool, Incarnation> {
        let mut heard = self.heard.lock().expect("starts lock");
        let of = heard.known.entry(worker).or_default();
        if of.newest > 0 && passes(of.newest, incarnation) {
            return Err(of.newest);
        }
        if of.newest == incarnation {
            return Ok(false);
        }
        *of = Known {
            newest: incarnation,
            before: of.newest,
        };
        heard.unwritten = true;
        let begins = self.dir.is_some() && !heard.writing;
        heard.writing |= begins;
        Ok(begins)
    }

    /// Whether news is left that no write took, as after a write that
    /// failed: the caller is then to call [`store`](Self::store).
    pub(crate) fn unstored(&self) -> bool {
        let mut heard = self.heard.lock().expect("starts lock");
        let begins = self.dir.is_some() && heard.unwritten && !heard.writing;
        heard.writing |= begins;
        begins
    }

    /// The write that [`hear`](Self::hear) or [`unstored`](Self::unstored)
    /// asked for does not take place: the next news, or the next call to
    /// `unstored`, asks for it again.
    pub(crate) fn unclaim(&self) {
        let mut heard = self.heard.lock().expect("starts lock");
        heard.writing = false;
    }

    /// From now on `to` hears of each write that failed, and first of those
    /// that failed before.
    pub(crate) fn report_to(&self, to: impl Fn(String) + Send + Sync + 'static) {
        let waiting = {
            let mut faults = self.faults.lock().expect("faults lock");
            faults.to = Some(Arc::new(to));
            std::mem::take(&mut faults.waiting)
        };
        for message in waiting {
            self.failed(message);
        }
    }

    /// A write failed: whoever [`report_to`](Self::report_to) named hears of
    /// it, or will.
    pub(crate) fn failed(&self, message: String) {
        let to = {
            let mut faults = self.faults.lock().expect("faults lock");
            match &faults.to {
                Some(to) => to.clone(),
                None => return faults.waiting.push(message),
            }
        };
        to(message);
    }

    /// The newest start known of `worker` before its start `incarnation`.
    pub(crate) fn before(&self, worker: WorkerId, incarnation: Incarnation) -> Option<Incarnation> {
        let heard = self.heard.lock().expect("starts lock");
        let of = heard.known.get(&worker)?;
        let before = match of.newest == incarnation {
            true => of.before,
            false => of.newest,
        };
        Some(before).filter(|&b| b > 0)
    }

    /// The newest start known of `worker`, if it passes its start
    /// `incarnation`.
    pub(crate) fn passing(
        &self,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Option<Incarnation> {
        let heard = self.heard.lock().expect("starts lock");
        let newest = heard.known.get(&worker)?.newest;
        Some(newest).filter(|&n| passes(n, incarnation))
    }

    /// How many starts of other workers it has heard of, with `own`, this
    /// worker's own start: the sum of the counts of the newest of each. It
    /// only grows, and tells how recent a record of the group is
    /// (protocol.md, section 2.5).
    pub(crate) fn heard_count(&self, own: Incarnation) -> u64 {
        let heard = self.heard.lock().expect("starts lock");
        let others = heard.known.values().map(|k| count(k.newest));
        others.fold(count(own), u64::saturating_add)
    }

    /// The workers it has heard a start of, sorted.
    pub(crate) fn workers(&self) -> Vec<WorkerId> {
        let heard = self.heard.lock().expect("starts lock");
        heard.known.keys().copied().collect()
    }

    /// Writes what is known to the data directory, if there is one, until no
    /// news is left: a worker that hears of thousands at once writes the
    /// whole list a few times, and keeps one thread for it. Called by the
    /// one that [`hear`](Self::hear) told to, and by no other at the same
    /// time. It blocks its thread. If it fails, the next news has it tried
    /// again.
    pub(crate) fn store(&self) -> std::io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let file = dir.join(STARTS);
        loop {
            let text: String = {
                let mut heard = self.heard.lock().expect("starts lock");
                if !heard.unwritten {
                    heard.writing = false;
                    return Ok(());
                }
                heard.unwritten = false;
                let line = |(w, k): (&WorkerId, &Known)| format!("{w} {} {}\n", k.newest, k.before);
                heard.known.iter().map(line).collect()
            };
            if let Err(e) = file.write(text.as_bytes()) {
                let mut heard = self.heard.lock().expect("starts lock");
                (heard.unwritten, heard.writing) = (true, false);
                return Err(e);
            }
        }
    }

    /// Marks the data directory as one whose state is of a line of starts
    /// that the start `known` of this worker passed. It blocks its thread.
    pub(crate) fn passed(&self, known: Incarnation) -> std::io::Result<()> {
        match &self.dir {
            Some(dir) => write(dir, known, true),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::OsPlatform;

    fn start(dir: &std::path::Path) -> std::io::Result<Taken> {
        take(&OsPlatform, Some(&StoragePath::files(dir)))
    }

    /// The incarnation of a start with this count, which drew `x`.
    fn at(count: u64, x: u64) -> Incarnation {
        count << 32 | x
    }

    #[test]
    fn each_start_counts_one_more_than_the_last() {
        let dir = tempfile::tempdir().unwrap();
        for n in 1..=3 {
            let taken = start(dir.path()).unwrap().get();
            assert_eq!(count(taken), n);
            let stored = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
            assert_eq!(stored.trim(), taken.to_string());
        }
    }

    /// Only a start that counts more is shown to come after another; two
    /// that count as many, as a start without its state and the one before
    /// it, tie.
    #[test]
    fn only_a_start_that_counts_more_succeeds_another() {
        assert!(succeeds(at(3, 1), at(2, 9)));
        assert!(!succeeds(at(2, 9), at(3, 1)));
        assert!(!succeeds(at(3, 1), at(3, 1)) && !ties(at(3, 1), at(3, 1)));
        assert!(!succeeds(at(3, 1), at(3, 9)) && ties(at(3, 1), at(3, 9)));
        assert!(!ties(at(3, 1), at(2, 1)));
    }

    /// A start that learns of a start of its worker it ties with goes on as
    /// the one after both, and stores it before it is used: a start after a
    /// crash right then counts more still, and never the count of either.
    #[test]
    fn a_start_that_learns_of_one_it_ties_with_stores_the_next_count_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut taken = start(dir.path()).unwrap();
        let tie = at(count(taken.get()), taken.get() as u32 as u64 ^ 1);
        taken.raise(&OsPlatform, tie).unwrap();
        let raised = taken.get();
        assert!(succeeds(raised, tie) && count(raised) == count(tie) + 1);
        let stored = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(stored.starts_with(&raised.to_string()), "{stored}");
        drop(taken);
        let after = start(dir.path()).unwrap().get();
        assert!(succeeds(after, raised), "{after} after {raised}");
    }

    /// Two starts from one state both count one more than it: each passes
    /// the other, so neither goes on from it once they know.
    #[test]
    fn two_starts_from_one_state_pass_each_other() {
        assert!(passes(at(3, 1), at(2, 9)) && !passes(at(2, 9), at(3, 1)));
        assert!(passes(at(3, 1), at(3, 9)) && passes(at(3, 9), at(3, 1)));
        assert!(!passes(at(3, 1), at(3, 1)));
    }

    /// A start without state passes what the group knows, and stores its
    /// incarnation before it is used.
    #[test]
    fn a_start_without_state_passes_the_starts_the_group_knows() {
        let dir = tempfile::tempdir().unwrap();
        let mut taken = start(dir.path()).unwrap();
        let known = at(700, 5);
        taken.raise(&OsPlatform, known).unwrap();
        let now = taken.get();
        assert!(taken.is_passed() && passes(now, known));
        taken.raise(&OsPlatform, known).unwrap();
        assert_eq!(taken.get(), now);
        assert!(passes(start(dir.path()).unwrap().get(), now));

        let mut nowhere = take(&OsPlatform, None).unwrap();
        nowhere.raise(&OsPlatform, known).unwrap();
        assert!(passes(nowhere.get(), known));
        assert!(nowhere.raise(&OsPlatform, u64::MAX).is_err());
    }

    /// State of a start that the group knows was not the last is set aside,
    /// found out while joining or while running, and the worker goes on as
    /// one that lost its state, past the start that passed it.
    #[test]
    fn state_that_was_passed_is_set_aside() {
        for joining in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let state = |at: &std::path::Path| at.join("registers").join("universe");
            let fill = |text: &str| {
                std::fs::create_dir_all(dir.path().join("registers")).unwrap();
                std::fs::write(state(dir.path()), text).unwrap();
            };
            start(dir.path()).unwrap();
            fill("old");
            let mut copy = start(dir.path()).unwrap();
            copy.raise(&OsPlatform, at(1, 3)).unwrap();
            assert!(!copy.is_passed() && state(dir.path()).exists());

            // Another start from the same state, or a later one.
            let known = match joining {
                true => copy.get() ^ 1,
                false => at(5, 3),
            };
            let taken = match joining {
                true => {
                    copy.raise(&OsPlatform, known).unwrap();
                    copy
                }
                false => {
                    let starts = KnownStarts::open(Some(&StoragePath::files(dir.path()))).unwrap();
                    starts.passed(known).unwrap();
                    start(dir.path()).unwrap()
                }
            };
            assert!(taken.is_passed() && passes(taken.get(), known));
            assert!(!state(dir.path()).exists());
            let aside = dir.path().join(ASIDE).join(known.to_string());
            assert_eq!(std::fs::read_to_string(state(&aside)).unwrap(), "old");

            // One that stops before it is settled is passed again, by the
            // incarnation it took; one that is settled goes on.
            fill("half");
            let again = start(dir.path()).unwrap();
            assert!(again.is_passed() && passes(again.get(), taken.get()));
            let aside = dir.path().join(ASIDE).join(taken.get().to_string());
            assert_eq!(std::fs::read_to_string(state(&aside)).unwrap(), "half");
            fill("new");
            again.settle().unwrap();
            let next = start(dir.path()).unwrap();
            assert!(!next.is_passed() && count(next.get()) == count(again.get()) + 1);
            assert!(state(dir.path()).exists());
        }
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for file in [FILE, STARTS] {
            std::fs::write(dir.path().join(file), "three").unwrap();
        }
        let invalid = ErrorKind::InvalidData;
        assert_eq!(start(dir.path()).err().unwrap().kind(), invalid);
        let starts = KnownStarts::open(Some(&StoragePath::files(dir.path())));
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
        let open = || KnownStarts::open(Some(&StoragePath::files(dir.path()))).unwrap();
        let starts = open();
        let (five, eight, nine) = (at(5, 7), at(8, 1), at(9, 2));
        assert_eq!(starts.hear(1, five), Ok(true));
        assert_eq!(starts.hear(1, five), Ok(false));
        assert_eq!(starts.hear(1, at(4, 9)), Err(five));
        assert_eq!(starts.hear(1, at(5, 8)), Err(five));
        // One write takes all that is heard until it ends.
        assert_eq!(starts.hear(2, nine), Ok(false));
        assert_eq!(starts.before(1, five), None);
        assert_eq!(starts.before(1, eight), Some(five));
        assert_eq!(starts.hear(1, eight), Ok(false));
        // Asked again by the same start, it still knows the one before.
        assert_eq!(starts.before(1, eight), Some(five));
        assert_eq!(starts.before(3, at(1, 1)), None);
        starts.store().unwrap();
        let again = open();
        assert_eq!(again.before(1, eight), Some(five));
        assert_eq!(again.workers(), [1, 2]);
        assert_eq!(again.hear(1, five), Err(eight));
        assert_eq!(again.hear(2, nine), Ok(false));
    }

    /// Files whose writes are counted, wait for a word to go on, and fail
    /// on demand.
    struct Slow {
        files: crate::storage::Files,
        begun: std::sync::mpsc::Sender<()>,
        go_on: Mutex<std::sync::mpsc::Receiver<std::io::Result<()>>>,
    }

    impl crate::storage::Storage for Slow {
        fn read(&self, path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
            self.files.read(path)
        }
        fn write(&self, path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
            self.begun.send(()).unwrap();
            self.go_on.lock().unwrap().recv().unwrap()?;
            self.files.write(path, bytes)
        }
        fn remove(&self, path: &std::path::Path) -> std::io::Result<()> {
            self.files.remove(path)
        }
        fn rename(&self, from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
            self.files.rename(from, to)
        }
        fn list(&self, path: &std::path::Path) -> std::io::Result<Vec<String>> {
            self.files.list(path)
        }
        fn lock(&self, path: &std::path::Path) -> std::io::Result<Option<crate::storage::Lock>> {
            self.files.lock(path)
        }
    }

    /// A worker that joins a large group hears of thousands of starts at
    /// once. One call writes them, in two writes: the one under way, and one
    /// more for all that was heard meanwhile. A crash in between leaves what
    /// the last write that ended had, whole.
    #[test]
    fn thousands_of_starts_heard_at_once_cost_two_writes() {
        const N: u64 = 3_000;
        let dir = tempfile::tempdir().unwrap();
        let (begun, begins) = std::sync::mpsc::channel();
        let (go, go_on) = std::sync::mpsc::channel();
        let slow = Slow {
            files: crate::storage::Files,
            begun,
            go_on: Mutex::new(go_on),
        };
        let slow = StoragePath::new(std::sync::Arc::new(slow), dir.path());
        let starts = KnownStarts::open(Some(&slow)).unwrap();
        let on_disk = || KnownStarts::open(Some(&StoragePath::files(dir.path()))).unwrap();

        assert_eq!(starts.hear(1, at(1, 1)), Ok(true));
        std::thread::scope(|s| {
            let write = s.spawn(|| starts.store());
            begins.recv().unwrap();
            let calls = (2..=N).filter(|w| starts.hear(*w, at(1, *w)).unwrap());
            assert_eq!(calls.count(), 0, "the write under way takes them");
            assert!(on_disk().workers().is_empty());
            go.send(Ok(())).unwrap();
            begins.recv().unwrap();
            assert_eq!(on_disk().workers(), [1], "older, and whole");
            go.send(Ok(())).unwrap();
            write.join().unwrap().unwrap();
        });
        assert!(begins.try_recv().is_err(), "no third write");
        assert_eq!(on_disk().workers(), (1..=N).collect::<Vec<_>>());

        // A write that fails loses no news: the next one takes it along.
        assert_eq!(starts.hear(N + 1, 1), Ok(true));
        go.send(Err(std::io::Error::other("full"))).unwrap();
        assert!(starts.store().is_err());
        assert_eq!(starts.hear(N + 2, 1), Ok(true));
        go.send(Ok(())).unwrap();
        starts.store().unwrap();
        assert_eq!(on_disk().workers(), (1..=N + 2).collect::<Vec<_>>());
    }
}
