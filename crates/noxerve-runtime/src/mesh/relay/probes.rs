//! What tests of other modules read of relaying, and do to it.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;

use super::{Link, Mesh};
use crate::{Failure, FailureKind};

/// What tests set of this worker's relaying, and read of it.
#[derive(Default)]
pub(crate) struct Probes {
    /// The hop limit of this worker's opens, if a test sets one.
    pub(crate) hops: Mutex<Option<u8>>,
    /// The `relay-open` frames this worker sent, and how many of them
    /// after their open had ended.
    opens: AtomicU64,
    late: AtomicU64,
    /// The members a direct link failed to, ever.
    unlinked: Mutex<BTreeSet<WorkerId>>,
}

impl Probes {
    /// This worker sends a `relay-open`; `late` if its open has ended.
    pub(crate) fn opened(&self, late: bool) {
        self.opens.fetch_add(1, Ordering::Relaxed);
        if late {
            self.late.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A direct link to `id` failed.
    pub(crate) fn unlinked(&self, id: WorkerId) {
        self.unlinked.lock().expect("probes lock").insert(id);
    }
}

impl Mesh {
    /// Sets the hop limit of this worker's relayed opens (tests only).
    pub(crate) fn set_hops(&self, hops: u8) {
        *self.relays.probes.hops.lock().expect("hops lock") = Some(hops);
    }

    /// The `relay-open` frames this worker sent, and how many of them
    /// after their open had ended (tests only).
    pub(crate) fn opens(&self) -> (u64, u64) {
        let probes = &self.relays.probes;
        let count = |c: &AtomicU64| c.load(Ordering::Relaxed);
        (count(&probes.opens), count(&probes.late))
    }

    /// Whether a direct link from this worker to `id` ever failed (tests
    /// only).
    pub(crate) fn was_unlinked(&self, id: WorkerId) -> bool {
        let unlinked = self.relays.probes.unlinked.lock().expect("probes lock");
        unlinked.contains(&id)
    }

    /// This worker's rounds of membership so far, which change as each
    /// round is over and the links machine has had it (tests only).
    pub(crate) fn rounds(&self) -> tokio::sync::watch::Receiver<u64> {
        self.leaving.rounds.subscribe()
    }

    /// The relays a stream to `to` would try, best first (tests only).
    pub(crate) fn relay_order(&self, to: WorkerId) -> Vec<WorkerId> {
        let hops = self.hop_limit();
        (self.relay_candidates(to, &[], hops).into_iter())
            .map(|c| c.worker)
            .collect()
    }

    /// Opens a relayed link to worker `to`, as a call does once no direct
    /// link opens (tests only).
    pub(crate) async fn relay_to(self: &Arc<Self>, to: WorkerId) -> Result<Arc<Link>, Failure> {
        let direct = Failure::new(FailureKind::Unavailable, "no direct link");
        self.relayed_link(to, direct).await
    }

    /// The open link pooled for worker `id` (tests only).
    pub(crate) fn pooled_link(&self, id: WorkerId) -> Option<Arc<Link>> {
        let pool = self.pool.lock().expect("pool lock");
        pool.get(&id).filter(|l| !l.is_closed()).cloned()
    }

    /// The streams this worker passes on, ends or waits to pass on (tests
    /// only).
    pub(crate) fn relay_streams(&self) -> usize {
        let streams = self.relays.streams.lock().expect("streams lock");
        streams.entries.len() + streams.pending.len()
    }

    /// Ends the link pooled for worker `id` at once (tests only).
    pub(crate) fn abort_pooled(&self, id: WorkerId) {
        if let Some(link) = self.pooled_link(id) {
            link.conn.abort();
        }
    }
}
