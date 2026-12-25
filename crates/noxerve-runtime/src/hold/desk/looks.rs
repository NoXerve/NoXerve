//! What the tests read of a worker's voter.

use noxerve_placement::WorkerId;
use noxerve_replication::hold::HoldVoter;

impl super::super::Hold {
    /// Whether this worker's voter keeps the hold for nobody: it knows no
    /// holder, or stored the release of the one it knows, and no tenure is
    /// open.
    pub(crate) fn voter_free(&self) -> bool {
        let d = self.rt.desk.durable();
        (d.holder.is_none() || d.released) && d.open.is_empty()
    }

    /// The set this worker's voter is pinned to.
    pub(crate) fn voter_pin(&self) -> Option<Vec<WorkerId>> {
        self.rt.desk.pinned()
    }

    /// Whether this worker's voter refuses `set` for good.
    pub(crate) fn voter_refuses(&self, set: &[WorkerId]) -> bool {
        self.rt.desk.refuses(set)
    }
}

/// What the sim tests see of a worker's voter.
impl super::super::HoldRt {
    /// Waits until `ready` holds of this worker's voter: each decision the
    /// voter takes, and each membership event it hears, is an event to look
    /// again on.
    pub(crate) async fn until_voter(&self, ready: impl Fn(&HoldVoter) -> bool) {
        loop {
            let decided = self.desk.decided.notified();
            tokio::pin!(decided);
            decided.as_mut().enable();
            // A copy, so that `ready` may take other locks.
            let voter = self.desk.lock().voter.clone();
            if ready(&voter) {
                return;
            }
            decided.await;
        }
    }

    /// Tells those that wait in [`until_voter`](Self::until_voter) that a
    /// membership event came.
    pub(in crate::hold) fn heard(&self) {
        self.desk.decided.notify_waiters();
    }

    /// Whether this worker's voter takes lifetime `incarnation` of `member`
    /// for over by membership's verdict.
    pub(crate) fn takes_for_dead(&self, member: WorkerId, incarnation: u64) -> bool {
        self.desk.lock().voter.takes_for_dead(member, incarnation)
    }
}
