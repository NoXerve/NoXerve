//! What the waits model forgets of a state, so that states that differ
//! only in it are one.

use super::*;

impl WaitsModel {
    /// Forgets what each candidate sent, by kind, unless the check keeps
    /// it ([`WaitsModel::counts`]).
    pub(super) fn forget_counts(&self, w: &mut World) {
        if !self.counts {
            w.by = Default::default();
            w.second = [0; 3];
        }
    }

    /// A voter's withdrawn round matters only to a pre-vote of it or an
    /// older one that may still come: one on its link, or, while pre-votes
    /// may still come late, the newest or the older one kept for that. Once
    /// none may, it is forgotten, which changes no answer and merges states
    /// that differ only in it.
    pub(super) fn forget_withdrawn(w: &mut World) {
        let World {
            voters,
            links,
            newest,
            older,
            lates,
            ..
        } = w;
        for (&id, voter) in VOTERS.iter().zip(voters.iter_mut()) {
            voter.forget_withdrawn_unless(|from, withdrawn| {
                let early = |r: &HoldRequest| {
                    matches!(
                        r,
                        HoldRequest::PreVote { round, .. }
                            | HoldRequest::Grant { round, .. }
                            | HoldRequest::Release { round, waits: true, .. }
                            if *round <= withdrawn
                    )
                };
                let on_link = links.get(&(from, id)).is_some_and(|queue| {
                    queue
                        .iter()
                        .any(|m| matches!(m, Msg::Request(r) if early(r)))
                });
                let late = *lates > 0
                    && (newest.get(&(from, id)).is_some_and(early)
                        || older.get(&(from, id)).is_some_and(early));
                on_link || late
            });
        }
    }
}
