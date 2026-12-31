//! The stable storage of a worker: whole files under its data directory.
//!
//! A worker keeps what must outlive its process (its incarnation, its hold
//! voters and register replicas, its blobs and their pins) as files that it
//! reads when it starts and replaces whole while it runs. [`Storage`] is
//! that much of a file system, and no more, so that a simulation can give a
//! worker storage of its own; the driver's platform says which one a worker
//! has ([`crate::driver::Platform::storage`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Result, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

mod lock;

pub(crate) use lock::of_key as lock_of_key;

/// A lock on a file ([`Storage::lock`]), until it is dropped.
pub(crate) type Lock = Box<dyn std::any::Any + Send>;

/// Files by path. See the module documentation.
pub(crate) trait Storage: Send + Sync + 'static {
    /// What the file at `path` holds; `None` if there is none.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>>;
    /// Writes `bytes` to `path`, with the directories above it. Once this
    /// returns, the file outlives a crash; a crash before that leaves the
    /// old contents or the new ones.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Removes the file at `path`, if there is one.
    fn remove(&self, path: &Path) -> Result<()>;
    /// Moves the file or directory at `from` to `to`, with the directories
    /// above it. Once this returns, the move outlives a crash.
    fn rename(&self, from: &Path, to: &Path) -> Result<()>;
    /// The names in the directory `path`, in ascending order; none if there
    /// is no such directory. A write that a crash cut off may have left a
    /// file whose name begins with `.` and ends in `.tmp`.
    fn list(&self, path: &Path) -> Result<Vec<String>>;
    /// Locks the file at `path`, which is made if there is none: nobody
    /// else gets the lock, in this process or another, until it is dropped
    /// or the process dies. `None` if someone has it, at once. Fails if
    /// the file system has no locks.
    fn lock(&self, path: &Path) -> Result<Option<Lock>>;
    /// Waits for the changes under way, and lets no other begin.
    fn close(&self) {}
}

/// The storage of one start of a worker: once the worker has left its
/// group, it changes no file any more ([`Storage::close`]), so that a later
/// start loads what this one wrote last.
pub(crate) struct OfStart {
    files: Arc<dyn Storage>,
    over: RwLock<bool>,
}

impl OfStart {
    pub(crate) fn new(files: Arc<dyn Storage>) -> Self {
        Self {
            files,
            over: RwLock::new(false),
        }
    }

    /// Makes a change, unless the start is over.
    fn change(&self, change: impl FnOnce(&dyn Storage) -> Result<()>) -> Result<()> {
        let over = self.over.read().expect("storage lock");
        if *over {
            return Err(std::io::Error::other("this worker has left its group"));
        }
        change(&*self.files)
    }
}

impl Storage for OfStart {
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        self.files.read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.change(|files| files.write(path, bytes))
    }

    fn remove(&self, path: &Path) -> Result<()> {
        self.change(|files| files.remove(path))
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.change(|files| files.rename(from, to))
    }

    fn list(&self, path: &Path) -> Result<Vec<String>> {
        self.files.list(path)
    }

    fn lock(&self, path: &Path) -> Result<Option<Lock>> {
        self.files.lock(path)
    }

    fn close(&self) {
        *self.over.write().expect("storage lock") = true;
    }
}

/// A path in a storage: a worker's data directory, or a file or directory
/// below it.
#[derive(Clone)]
pub(crate) struct StoragePath {
    storage: Arc<dyn Storage>,
    path: PathBuf,
}

impl StoragePath {
    pub(crate) fn new(storage: Arc<dyn Storage>, path: impl Into<PathBuf>) -> Self {
        Self {
            storage,
            path: path.into(),
        }
    }

    /// A path of this system's files.
    #[cfg(test)]
    pub(crate) fn files(path: impl Into<PathBuf>) -> Self {
        Self::new(Arc::new(Files), path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn join(&self, name: impl AsRef<Path>) -> Self {
        Self::new(self.storage.clone(), self.path.join(name))
    }

    /// The directory the path is in.
    pub(crate) fn parent(&self) -> Self {
        let parent = self.path.parent().unwrap_or(Path::new(""));
        Self::new(self.storage.clone(), parent)
    }

    /// The path whose last name has `suffix` added.
    pub(crate) fn with_suffix(&self, suffix: &str) -> Self {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        Self::new(self.storage.clone(), self.path.with_file_name(name))
    }

    pub(crate) fn read(&self) -> Result<Option<Vec<u8>>> {
        self.storage.read(&self.path)
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        self.storage.write(&self.path, bytes)
    }

    pub(crate) fn remove(&self) -> Result<()> {
        self.storage.remove(&self.path)
    }

    pub(crate) fn rename(&self, to: &Self) -> Result<()> {
        self.storage.rename(&self.path, &to.path)
    }

    /// The names in this directory, in ascending order, once the files that
    /// a crash cut off in the middle of a write are removed. Only a start
    /// may ask, before it writes anything there.
    pub(crate) fn open(&self) -> Result<Vec<String>> {
        let mut names = self.storage.list(&self.path)?;
        for name in names.extract_if(.., |n| is_unfinished(n)) {
            self.join(name).remove()?;
        }
        Ok(names)
    }

    /// [`Storage::close`], for the whole storage the path is in.
    pub(crate) fn close(&self) {
        self.storage.close();
    }
}

/// The durable stores of one worker that failed, each until it is stored
/// again. A store that fails is named here with how to try it again, and
/// what waits for it is held back with it. The worker tries each again on
/// each membership round, the one rhythm it keeps, and a store that comes
/// back, by that try or any other, lets go of what it held back. While one
/// fails, the worker says it is degraded.
pub(crate) struct Failing<C> {
    stores: Mutex<BTreeMap<&'static str, Failed<C>>>,
}

/// What is held back until a store comes back.
pub(crate) type HeldBack = Box<dyn FnOnce() + Send>;

/// One store that failed.
struct Failed<C> {
    /// Tries it again.
    again: fn(&C),
    held: Vec<HeldBack>,
}

impl<C> Default for Failing<C> {
    fn default() -> Self {
        Self {
            stores: Mutex::new(BTreeMap::new()),
        }
    }
}

impl<C> Failing<C> {
    /// The store `name` failed, and `again` tries it again.
    pub(crate) fn failed(&self, name: &'static str, again: fn(&C)) {
        let mut stores = self.stores.lock().expect("failing lock");
        stores.entry(name).or_insert_with(|| Failed {
            again,
            held: Vec::new(),
        });
    }

    /// The store `name` holds `then` back until it comes back. If it does
    /// not fail, `then` is given back, to go at once.
    pub(crate) fn hold_back(&self, name: &'static str, then: HeldBack) -> Option<HeldBack> {
        let mut stores = self.stores.lock().expect("failing lock");
        match stores.get_mut(name) {
            Some(failed) => {
                failed.held.push(then);
                None
            }
            None => Some(then),
        }
    }

    /// The store `name` succeeded: what it held back goes now.
    pub(crate) fn stored(&self, name: &str) {
        let failed = self.stores.lock().expect("failing lock").remove(name);
        for then in failed.into_iter().flat_map(|f| f.held) {
            then();
        }
    }

    /// Tries every store that failed again.
    pub(crate) fn retry(&self, on: &C) {
        let agains: Vec<fn(&C)> = {
            let stores = self.stores.lock().expect("failing lock");
            stores.values().map(|f| f.again).collect()
        };
        for again in agains {
            again(on);
        }
    }

    /// Whether a store fails.
    pub(crate) fn any(&self) -> bool {
        !self.stores.lock().expect("failing lock").is_empty()
    }
}

/// How the name of a file begins and ends whose write has not finished.
const UNFINISHED: (&str, &str) = (".", ".tmp");

fn is_unfinished(name: &str) -> bool {
    name.starts_with(UNFINISHED.0) && name.ends_with(UNFINISHED.1)
}

/// The files of this operating system.
pub(crate) struct Files;

/// `result`, with "there is none" as `None`.
fn found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Storage for Files {
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        found(std::fs::read(path))
    }

    /// Through a temporary file of its own, synced and renamed, so that two
    /// writes of the same file do not meet.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        make_dir(dir)?;
        let tmp = dir.join(format!(
            "{}{}.{}-{}{}",
            UNFINISHED.0,
            path.file_name().and_then(|n| n.to_str()).unwrap_or("item"),
            std::process::id(),
            crate::serve::next_temp(),
            UNFINISHED.1
        ));
        let written = (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written?;
        sync_dir(dir)
    }

    fn remove(&self, path: &Path) -> Result<()> {
        found(std::fs::remove_file(path)).map(|_| ())
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        let dir = to.parent().unwrap_or(Path::new("."));
        make_dir(dir)?;
        std::fs::rename(from, to)?;
        sync_dir(dir)?;
        // Else a crash might leave the file in both places.
        match from.parent() {
            Some(old) if old != dir => sync_dir(old),
            _ => Ok(()),
        }
    }

    fn list(&self, path: &Path) -> Result<Vec<String>> {
        let Some(entries) = found(std::fs::read_dir(path))? else {
            return Ok(Vec::new());
        };
        // The system gives them in no order of its own choosing.
        let mut names = BTreeSet::new();
        for entry in entries {
            if let Ok(name) = entry?.file_name().into_string() {
                names.insert(name);
            }
        }
        Ok(names.into_iter().collect())
    }

    fn lock(&self, path: &Path) -> Result<Option<Lock>> {
        lock::lock(path)
    }
}

/// Makes the directory `dir` with those above it, each durable: a synced
/// file in a directory that a crash takes back is gone with it.
fn make_dir(dir: &Path) -> Result<()> {
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    let above = dir.parent().unwrap_or(Path::new("."));
    make_dir(above)?;
    match std::fs::create_dir(dir) {
        // Another thread made it, and may not have synced it yet.
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => sync_dir(above),
    }
}

/// Makes what was made or renamed in `dir` durable.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let dir = match dir.as_os_str().is_empty() {
        true => Path::new("."),
        false => dir,
    };
    std::fs::File::open(dir)?.sync_all()
}

/// Windows cannot open a directory to sync it; its rename replaces the
/// file in one step.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_replaces_the_whole_file_and_leaves_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoragePath::files(dir.path());
        let file = root.join("a/b");
        assert_eq!(file.read().unwrap(), None);
        assert_eq!(root.join("a").open().unwrap(), Vec::<String>::new());
        file.remove().unwrap();
        file.write(b"a longer one").unwrap();
        file.write(b"two").unwrap();
        assert_eq!(file.read().unwrap(), Some(b"two".to_vec()));
        assert_eq!(root.join("a").open().unwrap(), ["b"]);
        let other = root.join("c/d");
        file.rename(&other).unwrap();
        assert_eq!(file.read().unwrap(), None);
        assert_eq!(other.read().unwrap(), Some(b"two".to_vec()));
        other.remove().unwrap();
        assert_eq!(other.read().unwrap(), None);
    }

    /// A crash in the middle of a write leaves a file that the next start
    /// removes, and nothing else.
    #[test]
    fn a_start_removes_the_files_of_writes_that_a_crash_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoragePath::files(dir.path());
        root.join("kept").write(b"whole").unwrap();
        std::fs::write(dir.path().join(".kept.7-1.tmp"), b"ha").unwrap();
        assert_eq!(root.open().unwrap(), ["kept"]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// The power goes at any byte of a write, or between its steps: the next
    /// start reads the old contents whole, or the new ones whole.
    #[test]
    fn a_write_cut_off_anywhere_leaves_the_old_contents_or_the_new() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoragePath::files(dir.path());
        let (old, new) = (b"set 1 2 3, value 7", b"set 1 2 3 4, value 8");
        for cut in 0..=new.len() {
            let file = root.join("key");
            file.write(old).unwrap();
            // Up to the rename, only the temporary file has changed.
            let tmp = dir.path().join(".key.7-1.tmp");
            std::fs::write(&tmp, &new[..cut]).unwrap();
            assert_eq!(root.open().unwrap(), ["key"]);
            assert_eq!(file.read().unwrap().as_deref(), Some(&old[..]), "{cut}");
        }
        // From the rename on, the file is the new one.
        let tmp = dir.path().join(".key.7-1.tmp");
        std::fs::write(&tmp, new).unwrap();
        std::fs::rename(&tmp, dir.path().join("key")).unwrap();
        assert_eq!(root.open().unwrap(), ["key"]);
        assert_eq!(root.join("key").read().unwrap().as_deref(), Some(&new[..]));
    }
}
