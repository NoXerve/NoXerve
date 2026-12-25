//! What tests of other modules read of relaying, and do to it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;

use super::{Link, Mesh, PeerId};
use crate::{Failure, FailureKind};

/// What tests set of this worker's relaying, and read of it.
#[derive(Default)]
pub(crate) struct Probes {
    /// The hop limit of this worker's opens, if a test sets one.
    pub(crate) hops: Mutex<Option<u8>>,
    /// The streams each of this worker's relayed opens opened, by the
    /// number of the open.
    opens: Mutex<BTreeMap<u64, u64>>,
    /// Whether the next relayed open panics.
    panics: AtomicBool,
    /// Each doubt membership came to, in the order of the world's events
    /// ([`crate::sim::order`]).
    doubted: Mutex<Vec<(WorkerId, u64)>>,
    /// Each `relay-open` this worker posted, as it posted it, in the same
    /// order, with the peer it opens a stream to.
    posted: Mutex<Vec<(u64, PeerId)>>,
    /// The members a direct link failed to, ever.
    unlinked: Mutex<BTreeSet<WorkerId>>,
}

impl Probes {
    /// Relayed open `number` opens a stream.
    pub(crate) fn opened_by(&self, number: u64) {
        *self
            .opens
            .lock()
            .expect("probes lock")
            .entry(number)
            .or_default() += 1;
    }

    /// Panics if a test asked the next relayed open to.
    pub(crate) fn may_panic(&self) {
        if self.panics.swap(false, Ordering::Relaxed) {
            panic!("a relayed open panics, as a test asked");
        }
    }

    /// This worker posts a `relay-open` to `to`: the link may write it
    /// later.
    pub(crate) fn posted(&self, to: PeerId) {
        let at = crate::sim::order();
        self.posted.lock().expect("probes lock").push((at, to));
    }

    /// Membership doubts `id`.
    pub(crate) fn doubted(&self, id: WorkerId) {
        let at = crate::sim::order();
        self.doubted.lock().expect("probes lock").push((id, at));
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

    /// The streams that relayed open `number` of this worker opened
    /// (tests only).
    pub(crate) fn opens_of(&self, number: u64) -> u64 {
        let opens = self.relays.probes.opens.lock().expect("probes lock");
        opens.get(&number).copied().unwrap_or(0)
    }

    /// Makes the next relayed open of this worker panic (tests only).
    pub(crate) fn panic_next_open(&self) {
        self.relays.probes.panics.store(true, Ordering::Relaxed);
    }

    /// When this worker posted each `relay-open` to `to`, in the order of
    /// the world's events (tests only).
    pub(crate) fn posted_to(&self, to: PeerId) -> Vec<u64> {
        let posted = self.relays.probes.posted.lock().expect("probes lock");
        (posted.iter()).filter(|p| p.1 == to).map(|p| p.0).collect()
    }

    /// When membership first doubted worker `id` after `since`, in the
    /// order of the world's events (tests only).
    pub(crate) fn doubted_since(&self, id: WorkerId, since: u64) -> Option<u64> {
        let doubted = self.relays.probes.doubted.lock().expect("probes lock");
        (doubted.iter())
            .find(|&&(w, at)| w == id && at >= since)
            .map(|&(_, at)| at)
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
        self.relay_to_counted(to).await.1
    }

    /// As [`relay_to`](Self::relay_to), and the number of the open whose
    /// outcome it is (tests only).
    pub(crate) async fn relay_to_counted(
        self: &Arc<Self>,
        to: WorkerId,
    ) -> (u64, Result<Arc<Link>, Failure>) {
        let direct = Failure::new(FailureKind::Unavailable, "no direct link");
        self.shared_open(to, direct).await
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
