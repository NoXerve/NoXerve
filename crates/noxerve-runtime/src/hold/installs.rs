//! A voter behind the moves of the set puts a request aside.
//!
//! A voter of this worker's set that missed the moves into it answers a
//! request of the candidate with the set it is pinned to, or with the moves
//! it knows, and does not take it. The candidate counts the request lost to
//! that voter, and this worker installs the moves on it. Nothing else would
//! bring the request to the voter again: once the voter says it installed
//! them, it counts as back, and the round under way asks it again, as one
//! does when a link to a voter opens again.
//!
//! The voter counts as back once for each install of the moves this worker
//! knows: one that answers as behind again after that, or that names older
//! moves, is installed again, and is not asked again until this worker
//! knows more moves.

use std::collections::BTreeMap;
use std::sync::Arc;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::MoveRequest;

use super::{HoldRt, RtState};
use crate::mesh::Mesh;

/// The voters this worker installed because they put a request of its
/// candidate aside: for each, how many moves the install carried, and
/// whether the voter has counted as back after it.
pub(super) type Installs = BTreeMap<WorkerId, (usize, bool)>;

impl HoldRt {
    /// Voter `from` put a request of the candidate aside, behind the moves
    /// this worker knows: it is installed. The candidate counted the
    /// request lost to it.
    pub(super) fn install_behind(&self, mesh: &Arc<Mesh>, st: &mut RtState, from: WorkerId) {
        let chain = st.moves.clone();
        let carried = chain.len();
        if st.installs.get(&from) != Some(&(carried, true)) {
            st.installs.insert(from, (carried, false));
        }
        self.send_move(mesh, from, MoveRequest::Install { chain });
    }

    /// Voter `from` installed the moves, or had: if it put a request of the
    /// candidate aside, it counts as back, once for those moves.
    pub(super) fn installed(&self, mesh: &Arc<Mesh>, st: &mut RtState, from: WorkerId) {
        let Some((_, back)) = st.installs.get_mut(&from) else {
            return;
        };
        if std::mem::replace(back, true) {
            return;
        }
        if let Some(c) = st.candidate_mut() {
            let out = c.voter_back(from);
            self.run(mesh, st, out);
        }
    }
}
