//! When a candidate asks for the hold, and when it stops asking.
//!
//! A candidate counts no rounds. It starts an attempt when the member wants
//! the hold and enough voters are in reach to grant it, and its pre-votes
//! wait at the voters that refuse them because another member holds: they
//! answer again once they can grant, to the best-ranked waiter first. So a
//! waiting candidate sends nothing while nothing changes.
//!
//! It keeps waiting only while it reaches a quorum of voters: below that,
//! it withdraws its pre-votes everywhere they may still wait, and asks
//! again when reach changes. Every voter then ranks only candidates that
//! could win, and one of them wins once links stop changing.
//!
//! A `back` to a holder that voters named goes once, when they first name
//! it. A holder announces itself to each worker whose link to it opens:
//! a candidate that waits on it and ranks before it tells it again then,
//! as the first `back` may have found no link. So does such a candidate
//! when its own link to a member that voters named opens, whether that
//! member holds or not. The member decides who ranks before whom, and
//! calls [`HoldCandidate::holder_heard`] only then.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::{HoldCandidate, Output, RoundId, Stamp, State, Wish};

impl HoldCandidate {
    /// `holder` announced that it holds, or a link to it opened: a waiting
    /// attempt that voters refused naming it tells it again that this
    /// candidate is back. Call it only if this member ranks before
    /// `holder`: the holder hands the hold to such a one, and to nobody
    /// after it, and a member that does not hold makes way for it.
    pub fn holder_heard(&mut self, holder: WorkerId) -> Vec<Output> {
        let State::PreVote { round } = &self.state else {
            return Vec::new();
        };
        match round.held_by.get(&holder) {
            Some(&kept) => self.back_to(&BTreeMap::from([(holder, kept)])),
            None => Vec::new(),
        }
    }

    /// Tells `member`, which voters named as holder in the attempt under
    /// way and which claims the hold, once more in this round that this
    /// candidate is back, with the epoch those voters keep for it.
    pub(super) fn tell_again(&mut self, member: WorkerId) -> Vec<Output> {
        let State::PreVote { round } = &mut self.state else {
            return Vec::new();
        };
        let Some(&kept) = round.held_by.get(&member) else {
            return Vec::new();
        };
        if !round.told_again.insert(member) {
            return Vec::new();
        }
        self.back_to(&BTreeMap::from([(member, kept)]))
    }

    /// Starts an attempt if the candidate is idle, the member wants the
    /// hold until it has it, enough voters are in reach, and the last
    /// attempt did not fail for a reason that no event announces. Call it
    /// whenever the member comes to want the hold; the candidate calls it
    /// itself on every other event that may allow an attempt.
    pub fn resume(&mut self) -> Vec<Output> {
        let wants = self.wish == Wish::Hold && !self.stalled;
        if !self.is_idle() || !wants || self.reach() < self.config.quorum() {
            return Vec::new();
        }
        self.start_attempt()
    }

    /// Whether the last attempt failed for a reason that no event
    /// announces: the next waits for the heartbeat or a voter that comes
    /// back.
    pub fn is_stalled(&self) -> bool {
        self.is_idle() && self.stalled
    }

    /// Asks again after an attempt that stalled, if the member still wants
    /// the hold: at membership's heartbeat, or when a voter comes back.
    pub(super) fn unstall(&mut self) -> Vec<Output> {
        if !self.is_idle() {
            return Vec::new();
        }
        self.stalled = false;
        self.resume()
    }

    /// How many voters may still grant the attempt under way, or one to
    /// come: those that said yes, and those in reach that a request reached
    /// and that were not proved to lie.
    pub(super) fn reach(&self) -> usize {
        let none = BTreeSet::new();
        let (yes, lost) = match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => (&round.yes, &round.lost),
            _ => (&none, &self.unreached),
        };
        let lied = self.liars();
        let out = |v: &WorkerId| self.gone.contains(v) || lost.contains(v) || lied.contains(v);
        let voters = self.config.voters.iter();
        voters.filter(|v| yes.contains(v) || !out(v)).count()
    }

    /// Whether every voter that membership counts in reach named another
    /// member as holder in this round, with an epoch newer than `token`. A
    /// voter's epochs only rise, so none of them keeps `token` for this
    /// candidate, or ever will again: a member that names it holder of
    /// `token` heard an older answer, and making way would release an
    /// epoch that no voter keeps. A voter that missed the release, or has
    /// not answered yet, keeps this false.
    pub(super) fn moved_past(&self, token: Stamp) -> bool {
        let State::PreVote { round } = &self.state else {
            return false;
        };
        let lied = self.liars();
        let reached: Vec<_> = (self.config.voters.iter())
            .filter(|v| !self.gone.contains(v))
            .collect();
        !reached.is_empty()
            && reached
                .iter()
                .all(|v| !lied.contains(v) && round.moved.get(v).is_some_and(|&kept| kept > token))
    }

    /// Tells every voter at which a pre-vote of this candidate may wait, or
    /// which may name it, that it withdraws, as of `round`.
    pub(super) fn withdraw_at(&mut self, round: RoundId) -> Vec<Output> {
        let open = std::mem::take(&mut self.open);
        open.into_iter()
            .map(|v| Output::Withdraw(v, round))
            .collect()
    }
}
