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

use super::{HoldCandidate, Output, RoundId, State, Wish};

impl HoldCandidate {
    /// `holder` announced that it holds, or a link to it opened: a waiting
    /// attempt that voters refused naming it tells it again that this
    /// candidate is back. Call it only if this member ranks before
    /// `holder`: the holder hands the hold to such a one, and to nobody
    /// after it, and a member that does not hold makes way for it.
    pub fn holder_heard(&mut self, holder: WorkerId) -> Vec<Output> {
        self.lost_backs.remove(&holder);
        let State::PreVote { round } = &self.state else {
            return Vec::new();
        };
        match round.held_by.get(&holder) {
            Some(&kept) => self.back_to(&BTreeMap::from([(holder, kept)])),
            None => Vec::new(),
        }
    }

    /// No way took a `back` with `claims` to `member`: the claim counts as
    /// not made until `member` is heard of again ([`holder_heard`]), or a
    /// way to it may be back ([`voter_back`]). An
    /// epoch kept for a handover from `member` alone, which then never
    /// comes, is released as when an attempt fails again (rule 12): now if
    /// the candidate is idle, and by ending the attempt and asking anew if
    /// it waits. A member that is told no more changes nothing.
    ///
    /// The voters that name `member` as holder count out of reach on
    /// membership's word alone ([`members_apart`]), never on a link that
    /// closed: a holder that crashed closes its links at once, and its
    /// voters free themselves once membership tells them it is dead.
    ///
    /// [`members_apart`]: Self::members_apart
    /// [`holder_heard`]: Self::holder_heard
    /// [`voter_back`]: Self::voter_back
    pub fn back_lost(&mut self, member: WorkerId) -> Vec<Output> {
        if self.wish != Wish::Hold {
            return Vec::new();
        }
        let fresh = self.lost_backs.insert(member);
        let kept_for_it = fresh
            && self.stray.is_some()
            && self.kept_for.remove(&member)
            && self.kept_for.is_empty();
        if kept_for_it {
            return match self.state {
                State::Idle => self.release_kept(),
                State::PreVote { .. } => self.fail_attempt(false),
                _ => Vec::new(),
            };
        }
        Vec::new()
    }

    /// The members that voters named as holders in the attempt under way.
    pub fn named_holders(&self) -> Vec<WorkerId> {
        match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => {
                round.held_by.keys().copied().collect()
            }
            _ => Vec::new(),
        }
    }

    /// The newest epoch that voters named `holder` for keep for it, in the
    /// attempt under way.
    pub fn named_epoch(&self, holder: WorkerId) -> Option<crate::Stamp> {
        match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => {
                round.held_by.get(&holder).copied()
            }
            _ => None,
        }
    }

    /// The candidate's rank changed while it asks, and it now ranks before
    /// `holder`, a member that voters named as holder in the attempt under
    /// way: `holder` hears again that this one is back, now with its new
    /// rank. The claim it sent carries the old one, and a holder that now
    /// ranks after it would not make way for it, nor would anything else
    /// tell it. A member that ranks before this one is told nothing again:
    /// it would not make way for it whatever rank it heard, and what else
    /// a `back` tells it, it heard with the first.
    pub fn tell_rank(&self, holder: WorkerId) -> Vec<Output> {
        match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => {
                match round.held_by.get(&holder) {
                    Some(&kept) => self.back_to(&BTreeMap::from([(holder, kept)])),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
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
        let wants = self.wish == Wish::Hold && !self.stalled && self.made_way_at.is_empty();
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

    /// Tells every voter at which a pre-vote of this candidate may wait, or
    /// which may name it, that it withdraws, as of `round`.
    pub(super) fn withdraw_at(&mut self, round: RoundId) -> Vec<Output> {
        let open = std::mem::take(&mut self.open);
        open.into_iter()
            .map(|v| Output::Withdraw(v, round))
            .collect()
    }
}
