//! What keeps a voter that is not pinned from granting a first set. Its
//! worker catches up, may have held a pin it lost, or has not heard again
//! a worker that may name a set in use (docs/protocol.md, unheard workers,
//! and voter set, rule 7).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use noxerve_placement::WorkerId;

use super::HoldRt;
use crate::machines::pins::Object;
use crate::mesh::Mesh;

impl HoldRt {
    /// The hold as an object whose pins workers name.
    pub(super) fn object(&self) -> Object {
        Object::Hold(self.name.clone())
    }

    /// Whether the voter dropped its first pin, as its stored state says
    /// ([`super::desk::Desk::dropped`]).
    pub(crate) fn dropped(&self) -> bool {
        self.desk.dropped()
    }

    /// Whether this worker has not heard again, for this hold, a worker of
    /// the hold's scope in its view, since it lost its state or since its
    /// voter dropped its pin.
    pub(super) fn unheard(&self, mesh: &Mesh) -> bool {
        let scope = self.scoped(mesh);
        let object = self.object();
        mesh.pins(|p| p.has_unheard(scope.members().iter().copied(), &object))
    }

    /// Tells the hold that its worker heard a worker again, so that a dead
    /// set it was not told of yet is judged again.
    pub(crate) fn heard_again(&self) {
        self.wake.notify_one();
    }

    /// The set placement over this worker's base gives for a request that
    /// names `voters`, which a voter not pinned grants alone, if any; `None`
    /// while that voter cannot vote. It cannot while this worker catches
    /// up, or, not pinned (`unpinned`), while a worker of the hold's scope
    /// in its view is not heard again for the hold, nor on a set of which
    /// those not heard again and it may be a quorum, as one of them may be
    /// pinned to a set in use, beside which its vote would make a second
    /// majority. Nor, not pinned, while it cannot store its universe, which
    /// `unstored` says. What it heard names the first set in use it stands
    /// on (rule 1).
    pub(super) fn agreed(
        &self,
        mesh: &Arc<Mesh>,
        voters: &[WorkerId],
        unpinned: bool,
        unstored: &AtomicBool,
    ) -> Option<Vec<WorkerId>> {
        let object = self.object();
        let quiet = mesh.pins(|p| p.is_catching_up() || p.withholds(voters, &object));
        if quiet || unpinned && self.unheard(mesh) {
            return None;
        }
        if unpinned {
            if !mesh.state.keeps_lists(mesh) {
                unstored.store(true, Ordering::Relaxed);
                return None;
            }
            self.look_for_two(mesh, &mut self.lock());
        }
        Some(self.placed(mesh, voters).unwrap_or_default())
    }
}
