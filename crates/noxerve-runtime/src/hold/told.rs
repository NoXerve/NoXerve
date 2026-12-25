//! What the candidate last told each member that voters named as holder:
//! the rank its last `back` carried. A member that took a `back` whose rank
//! ranks before it made way on it, and is not told each new rank as views
//! change. The record holds only while that `back` may still stand: it is
//! forgotten when the way to the member changes, when the member starts
//! anew, when it keeps another epoch, and when the candidate asks anew.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::RoundId;

/// The rank of the last `back` to each member, and the epoch it was about.
#[derive(Debug, Default)]
pub(super) struct Told {
    /// The pre-vote round of the candidate's attempt that the record is of.
    round: Option<RoundId>,
    ranks: BTreeMap<WorkerId, (u32, Stamp)>,
}

impl Told {
    /// A `back` with `rank` went to `member`, about the epoch `token` that
    /// voters keep for it.
    pub(super) fn sent(&mut self, member: WorkerId, token: Stamp, rank: u32) {
        self.ranks.insert(member, (rank, token));
    }

    /// The candidate starts an attempt with a pre-vote of round `round`: a
    /// `back` of another attempt says nothing of this one. The grant round
    /// of the same attempt keeps what its pre-vote round told.
    pub(super) fn asks(&mut self, round: RoundId) {
        if self.round != Some(round) {
            self.round = Some(round);
            self.ranks.clear();
        }
    }

    /// The way to `member` changed, or it started anew: a `back` sent
    /// before may never have been taken, or was taken by a process that
    /// keeps nothing of it.
    pub(super) fn forget(&mut self, member: WorkerId) {
        self.ranks.remove(&member);
    }

    /// Whether `member`, for which voters keep the epoch `token` and which
    /// ranks at `place`, needs a new rank of this candidate that ranks
    /// before it: no `back` about that epoch that ranked before it went
    /// since the way to it last changed.
    pub(super) fn needs(&self, member: WorkerId, token: Stamp, place: usize) -> bool {
        let made_way = |&(rank, told): &(u32, Stamp)| told == token && (rank as usize) < place;
        !self.ranks.get(&member).is_some_and(made_way)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMBER: WorkerId = 7;

    fn stamp(epoch: u64) -> Stamp {
        Stamp { epoch, sequence: 0 }
    }

    fn round(seq: u64) -> RoundId {
        RoundId {
            incarnation: 1,
            seq,
        }
    }

    #[test]
    fn a_member_that_took_a_rank_before_it_needs_no_new_one() {
        let mut told = Told::default();
        told.asks(round(1));
        told.sent(MEMBER, stamp(5), 3);
        assert!(!told.needs(MEMBER, stamp(5), 6));
        // The views changed, and the member now ranks before the rank told.
        assert!(told.needs(MEMBER, stamp(5), 3));
    }

    #[test]
    fn a_back_lost_on_a_link_that_closed_is_told_again() {
        let mut told = Told::default();
        told.asks(round(1));
        told.sent(MEMBER, stamp(5), 3);
        // The link closed before the member took the `back`.
        told.forget(MEMBER);
        assert!(told.needs(MEMBER, stamp(5), 6));
        // A link opened again, after a `back` went on the old one.
        told.sent(MEMBER, stamp(5), 3);
        told.forget(MEMBER);
        assert!(told.needs(MEMBER, stamp(5), 6));
    }

    #[test]
    fn a_new_epoch_or_a_new_attempt_is_told_again() {
        let mut told = Told::default();
        told.asks(round(1));
        told.sent(MEMBER, stamp(5), 3);
        // The member made way and asked again, and holds a newer epoch.
        assert!(told.needs(MEMBER, stamp(8), 6));
        // The candidate asks anew.
        told.asks(round(1));
        assert!(!told.needs(MEMBER, stamp(5), 6));
        told.asks(round(2));
        assert!(told.needs(MEMBER, stamp(5), 6));
    }
}
