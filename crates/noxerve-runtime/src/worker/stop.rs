//! How a worker ends: it drains, or is shut down at once.

use std::time::Duration;

use super::{Health, Worker};
use crate::mesh::leave::Handover;

/// How a [`Worker::drain`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drained {
    /// How many calls were still running when the worker left: 0 when all
    /// finished.
    pub running: usize,
    /// Whether a worker that stays holds what the worker's maps held.
    pub handover: Handover,
}

impl Worker {
    /// Drains the worker, then shuts it down: it announces
    /// [`Health::Draining`], so that keyed work goes to other workers;
    /// waits for the group to hear it; lets the calls it runs finish; and
    /// leaves, as [`shutdown`](Self::shutdown) does. It waits `grace` at
    /// most for the calls.
    pub async fn drain(self, grace: Duration) -> Drained {
        let driver = self.mesh().driver.clone();
        let deadline = driver.deadline(grace);
        self.set_health(Health::Draining);
        // Gossip reaches every member within a few membership rounds.
        let spread = crate::mesh::ROUND * 3;
        driver.until(deadline.min(driver.deadline(spread))).await;
        let running = self.mesh().in_flight.idle(&driver, deadline).await;
        let handover = self.shutdown().await;
        Drained { running, handover }
    }

    /// Leaves the group, tells the others, closes every link and stops
    /// serving. A hosted component's `lifecycle.stop` runs.
    ///
    /// The worker first hands over what it has: its holds, and then the
    /// entries of its maps, which it keeps until one worker that stays
    /// holds them all. Returns whether one does; if not, an
    /// [`Event::Fault`] says so too. From the handover of the maps on,
    /// every write and every call through a handle of this worker fails
    /// with `unavailable`. A worker that a later start of it passed
    /// ([`Event::Superseded`](crate::Event::Superseded)) waits for nobody:
    /// it hands nothing over.
    ///
    /// Once it returns, this start sends, answers and stores nothing more,
    /// whoever still has a handle on it: the program may start the worker
    /// again with the same key and data directory.
    ///
    /// By then the worker listens nowhere. Every address it listened on is
    /// free, so the program may listen there again, and start the worker
    /// again on the same port. A dial to the worker follows one rule.
    /// While the worker leaves and releases its listeners, the dial is
    /// refused at once. Once the worker is gone, nobody answers on QUIC,
    /// which reads no refusal of the operating system, so the dial ends at
    /// the dialer's own deadline, or earlier on membership's verdict that
    /// the worker left, which ends a member's dial for it. A dial lives
    /// while someone waits for its outcome, so one that a caller with no
    /// member shares runs on for that caller. On a Unix socket it fails at
    /// once.
    ///
    /// Nothing else ends a worker while its async runtime runs: one whose
    /// handles are all dropped still serves its group, and starting it
    /// again in this process fails with [`WorkerError::Running`].
    ///
    /// Shut down through several handles at once, the worker ends once, and
    /// each call returns the same when it has.
    pub async fn shutdown(self) -> Handover {
        *self.inner.ended.get_or_init(|| self.end()).await
    }

    async fn end(&self) -> Handover {
        let handover = self.mesh().leave().await;
        let stop = self.inner.stop.lock().expect("stop lock").take();
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
        let served = self.inner.served.lock().expect("served lock").take();
        if let Some(served) = served {
            let _ = served.await;
        }
        // Dropped with the lock released. What a function keeps may take
        // locks as it goes, this one among them.
        let functions = std::mem::take(&mut *self.inner.native.lock().expect("native lock"));
        drop(functions);
        self.inner.claim.end().await;
        handover
    }
}

#[cfg(all(test, unix))]
mod tests;
