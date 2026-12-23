//! A candidate that makes way for a better-ranked member that a voter
//! names.
//!
//! A voter that names a member grants only that one while it names it
//! (voter rule 3): a yes it gave another member before, which that member
//! still counts, is a yes that member lost. Its grant there is refused
//! with [`Refusal::Named`], and once the attempt fails it makes way: the
//! pre-vote waits at that voter, which keeps it, and the member asks
//! again only once that voter says more of it, as when the member named
//! holds, goes, or asks again, or the link to the voter closes, or the
//! voter is out of reach. So a member that a better-ranked one displaces
//! fails once for it, and the better one never fails for it: two
//! candidates cannot take turns at failing each other for ever.

use super::*;

impl HoldCandidate {
    /// The voters that refused this member's grant naming a better-ranked
    /// member, where its pre-vote waits: until one of them says more of
    /// it, it starts no attempt.
    pub fn made_way_at(&self) -> &BTreeSet<WorkerId> {
        &self.made_way_at
    }

    /// Notes a grant of the round under way that `voter` refused naming
    /// a better-ranked member.
    pub(super) fn note_named(&mut self, voter: WorkerId, reply: &HoldReply) {
        if let HoldReply::Refused {
            round,
            refusal: Refusal::Named { .. },
            ..
        } = reply
            && matches!(&self.state, State::Grant { round: r, .. } if r.id == *round)
        {
            self.made_way_at.insert(voter);
        }
    }

    /// The grant round under way failed: if a voter refused it naming a
    /// better-ranked member, the candidate makes way. Its pre-vote waits
    /// at each such voter, and it starts no attempt until one of them
    /// says more of it ([`woken`](Self::woken)); otherwise the attempt
    /// fails as one that met another member's grants, and it asks again.
    ///
    /// A voter that refused the grant `named` stored nothing, and keeps no
    /// epoch for this member, as it names only while nobody holds there:
    /// the release of the epoch asked for skips it. Stored there, that
    /// release would void a grant of the same epoch to the member it names,
    /// which chose its epoch from what the same voters said, and the two
    /// would go on voiding each other's.
    ///
    /// A voter that refused it so, and answered its pre-vote again during
    /// the grant round, said more already, and that pre-vote is withdrawn:
    /// the candidate makes way nowhere, and asks again.
    pub(super) fn fail_grant(&mut self) -> Vec<Output> {
        let spoke = matches!(&self.state, State::Grant { round, .. }
            if round.spoke.iter().any(|v| self.made_way_at.contains(v)));
        if self.made_way_at.is_empty() || spoke {
            self.made_way_at.clear();
            return self.fail_attempt(false);
        }
        let at = self.made_way_at.clone();
        let mut out = self.fail_attempt(false);
        out.retain(|o| !matches!(o, Output::Withdraw(v, _) if at.contains(v)));
        self.open.extend(at.iter().copied());
        self.release_past_made_way(&mut out);
        out
    }

    /// Leaves the voters where this member made way out of the release
    /// round under way, which `out` begins: each stored nothing for it,
    /// and counts as one that keeps nothing for it. Taken there, the
    /// release would end the pre-vote that waits there for this member's
    /// turn, as a release ends each older attempt of its member, and the
    /// member would wait for a word that never comes. So also when the
    /// epoch asked for is kept after the attempt, and released later
    /// ([`release_kept`](Self::release_kept)).
    pub(super) fn release_past_made_way(&mut self, out: &mut Vec<Output>) {
        let at = self.made_way_at.clone();
        if at.is_empty() {
            return;
        }
        if let State::Releasing {
            round,
            successor: None,
            ..
        } = &mut self.state
        {
            out.retain(
                |o| !matches!(o, Output::Request(v, HoldRequest::Release { .. }) if at.contains(v)),
            );
            round.yes.extend(at);
            out.extend(self.tally(false));
        }
    }

    /// A pre-vote reply from `voter`, where this member made way: the
    /// voter's word changed, and it asks again, or, if it wants the hold
    /// no more or cannot ask, withdraws there. `None` for any other reply.
    pub(super) fn woken(&mut self, voter: WorkerId, reply: &HoldReply) -> Option<Vec<Output>> {
        if !matches!(reply, HoldReply::PreVote { .. })
            || self.is_attempting()
            || !self.made_way_at.contains(&voter)
        {
            return None;
        }
        Some(self.wake(voter, reply.round()))
    }

    /// The link to `voter` closed, or it went out of reach: the pre-vote
    /// that waited there for this member's turn is gone, and it asks
    /// again if it made way there.
    pub(super) fn made_way_ends(&mut self, voter: WorkerId) -> Vec<Output> {
        match self.made_way_at.contains(&voter) {
            true => {
                self.made_way_at.clear();
                self.resume()
            }
            false => Vec::new(),
        }
    }

    /// Asks again after making way, now if idle and once idle otherwise.
    /// If it asks nothing, a pre-vote of `round` that may wait at `voter`
    /// or name this member there is withdrawn.
    fn wake(&mut self, voter: WorkerId, round: RoundId) -> Vec<Output> {
        self.made_way_at.clear();
        let out = self.resume();
        if !out.is_empty() || !self.is_idle() {
            return out;
        }
        self.open.remove(&voter);
        vec![Output::Withdraw(voter, round)]
    }
}
