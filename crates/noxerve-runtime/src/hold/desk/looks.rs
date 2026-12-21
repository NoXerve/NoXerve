//! What the tests read of a worker's voter.

use noxerve_placement::WorkerId;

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
