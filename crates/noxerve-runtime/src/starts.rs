//! The workers that run in this process, so that a worker does not start
//! while an earlier start of it still runs (protocol.md, section 2.5).
//!
//! A worker runs until [`Worker::shutdown`] returns, also when the program
//! has dropped every handle on it: it still answers its group then. A
//! second start of it would share its peer key, and the group would take
//! the state of either for the state of one worker. So a start claims its
//! peer key before it touches the data directory, and the claim ends with
//! the start: at the end of a shutdown, when starting fails, or when the
//! executor that ran its tasks is gone.
//!
//! [`Worker::shutdown`]: crate::Worker::shutdown

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use noxerve_net::PeerId;
use tokio::sync::oneshot;

use crate::driver::Driver;

/// The peer keys of the workers that run.
#[derive(Debug, Default)]
pub(crate) struct Starts(Mutex<BTreeSet<PeerId>>);

impl Starts {
    /// Claims `peer` for one start; `None` while an earlier one runs.
    pub(crate) fn claim(self: &Arc<Self>, peer: PeerId) -> Option<Claim> {
        let new = self.0.lock().expect("starts lock").insert(peer);
        new.then(|| Claim {
            starts: self.clone(),
            peer,
        })
    }
}

/// One start's claim on its peer key, until it is dropped.
#[derive(Debug)]
pub(crate) struct Claim {
    starts: Arc<Starts>,
    peer: PeerId,
}

impl Claim {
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
