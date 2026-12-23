//! What tests of other modules read of relaying, and do to it.

use std::sync::Arc;

use noxerve_placement::WorkerId;

use super::{Link, Mesh};
use crate::{Failure, FailureKind};

impl Mesh {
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
