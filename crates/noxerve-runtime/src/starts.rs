//! What a start of a worker has for itself while it runs, so that the
//! worker does not run twice (protocol.md, section 2.5).
//!
//! A worker runs until [`Worker::shutdown`] returns, also when the program
//! has dropped every handle on it: it still answers its group then. A
//! second start of it would share its peer key, and the group would take
//! the state of either for the state of one worker; or it would share its
//! data directory, and each would write over the other's state. So a start
//! claims both before it writes anything: the peer key among the workers
//! of this process ([`Starts`]), and the key file and the data directory
//! with the operating system's lock on a file ([`Storage::lock`]), which
//! other processes see too. The claim ends with the start: at the end of a
//! shutdown, when starting fails, when the executor that ran its tasks is
//! gone, or when the process dies.
//!
//! [`Worker::shutdown`]: crate::Worker::shutdown
//! [`Storage::lock`]: crate::storage::Storage::lock

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex};

use noxerve_net::{PeerId, PeerKey};
use tokio::sync::oneshot;

use crate::driver::{Driver, Platform};
use crate::serve::worker_id;
use crate::storage::{Lock, lock_of_key};
use crate::worker::WorkerError;

/// The file under the data directory that a start locks.
const LOCK: &str = "lock";

/// The peer keys of the workers that run in this process.
#[derive(Debug, Default)]
pub(crate) struct Starts(Mutex<BTreeSet<PeerId>>);

impl Starts {
    fn has(&self, peer: &PeerId) -> bool {
        self.0.lock().expect("starts lock").contains(peer)
    }
}

/// What one start has for itself, until it is dropped.
pub(crate) struct Claim {
    starts: Arc<Starts>,
    peer: PeerId,
    locks: Vec<Lock>,
}

impl Claim {
    /// Claims the peer key `key`, with the lock on its file if it has one,
    /// and the data directory.
    pub(crate) fn new(
        platform: &dyn Platform,
        key: &PeerKey,
        key_lock: Option<Lock>,
        data_dir: Option<&Path>,
    ) -> Result<Self, WorkerError> {
        let (starts, peer) = (platform.starts(), key.peer_id());
        if !starts.0.lock().expect("starts lock").insert(peer) {
            return Err(WorkerError::Running(worker_id(&peer)));
        }
        let mut claim = Claim {
            starts,
            peer,
            locks: key_lock.into_iter().collect(),
        };
        if let Some(dir) = data_dir {
            claim.locks.push(lock(platform, &dir.join(LOCK), dir)?);
        }
        Ok(claim)
    }

    /// Keeps the claim in a task of `driver`, so that it ends with the
    /// tasks of the worker if their executor goes, whoever still has a
    /// handle on the worker.
    pub(crate) fn keep(self, driver: &Driver) -> Kept {
        let (end, ends) = oneshot::channel::<()>();
        let (ended, gone) = oneshot::channel::<()>();
        driver.spawn(async move {
            let _ = ends.await;
            drop(self);
            drop(ended);
        });
        Kept(Mutex::new(Some((end, gone))))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // The locks first: a start of this process that finds the key free
        // finds them free too.
        self.locks.clear();
        let mut running = self.starts.0.lock().expect("starts lock");
        running.remove(&self.peer);
    }
}

/// The claim of a worker that runs.
#[derive(Debug)]
pub(crate) struct Kept(Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>);

impl Kept {
    /// Ends the claim: once this returns, the worker can start again.
    pub(crate) async fn end(&self) {
        let claim = self.0.lock().expect("claim lock").take();
        if let Some((end, gone)) = claim {
            drop(end);
            let _ = gone.await;
        }
    }
}

/// Locks `path`, for a start that uses `what`.
fn lock(platform: &dyn Platform, path: &Path, what: &Path) -> Result<Lock, WorkerError> {
    let lock = platform.storage().lock(path)?;
    lock.ok_or_else(|| WorkerError::Locked(what.to_path_buf()))
}

/// The peer key in the file at `path`, which is locked before it is read,
/// or made if there is none, or only an empty file: two first starts at
/// once do not make two keys.
pub(crate) fn key_in(platform: &dyn Platform, path: &Path) -> Result<(PeerKey, Lock), WorkerError> {
    let locked = match lock(platform, &lock_of_key(path), path) {
        // Which worker it is, if it runs in this process.
        Err(WorkerError::Locked(path)) => {
            return Err(match PeerKey::load(&path) {
                Ok(key) if platform.starts().has(&key.peer_id()) => {
                    WorkerError::Running(worker_id(&key.peer_id()))
                }
                _ => WorkerError::Locked(path),
            });
        }
        other => other?,
    };
    // Locking makes an empty file where there was none, and so may another
    // start that did not get the lock, or that ended before it had a key.
    let has_none = match std::fs::metadata(path) {
        Ok(file) => file.len() == 0,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(e) => return Err(e.into()),
    };
    let key = if has_none {
        let key = PeerKey::generate()?;
        key.save(path)?;
        key
    } else {
        PeerKey::load(path)?
    };
    Ok((key, locked))
}
