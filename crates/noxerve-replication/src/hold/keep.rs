//! Keeping a hold: when a holder asks the voters, and when it stops.
//!
//! A holder counts no rounds. It asks the voters when something happened
//! that may have cost it the hold, or that brings back a voter that missed
//! its grant, and an idle hold costs no message. What it waits for ends by
//! an event too: a voter answers, the request finds no way to it
//! ([`HoldCandidate::unreachable`]), or the link that took the request
//! closes ([`HoldCandidate::link_closed`]).

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{HoldCandidate, HoldEvent, Output, State, StopReason};

impl HoldCandidate {
    /// Asks the voters now whether the token is still theirs: once a
    /// majority answers so, [`HoldEvent::Confirmed`] follows. Narrows,
    /// before an effect on a sink that cannot check tokens, the time in
    /// which a newer holder may exist unknown to this one; it cannot close
    /// it. Does nothing unless holding.
    ///
    /// With a round under way, whose votes may be older than this question,
    /// the next round starts once that one succeeds, and the voters that it
    /// did not reach are asked again at once. So rounds end however often
    /// the program asks.
    pub fn confirm(&mut self) -> Vec<Output> {
        let State::Holding { confirm, again, .. } = &mut self.state else {
            return Vec::new();
        };
        if confirm.is_none() {
            return self.start_confirm();
        }
        *again = true;
        self.ask_once_more()
    }

    /// Whether this member holds, and too few voters can be asked now to
    /// confirm it.
    pub fn is_unconfirmed(&self) -> bool {
        matches!(
            self.state,
            State::Holding {
                unconfirmed: true,
                ..
            }
        )
    }

    /// Membership's heartbeat: an unconfirmed holder asks again the voters
    /// whose vote it lacks, and a candidate whose last attempt stalled asks
    /// again. Anyone else does nothing.
    pub fn heartbeat(&mut self) -> Vec<Output> {
        match self.is_unconfirmed() {
            true => self.ask_once_more(),
            false if self.is_stalled() => self.unstall(),
            false => Vec::new(),
        }
    }

    /// Asks again the voters that the confirm round under way did not
    /// reach, and, if it waits for voters to come back, those that refused:
    /// the holder that one named may have let go since.
    fn ask_once_more(&mut self) -> Vec<Output> {
        let State::Holding {
            unconfirmed,
            confirm: Some(round),
            ..
        } = &mut self.state
        else {
            return Vec::new();
        };
        let mut voters = std::mem::take(&mut round.lost);
        if *unconfirmed {
            voters.append(&mut round.no);
        }
        self.ask(voters)
    }

    /// Takes in that membership suspected this member, or declared it dead.
    /// Voters may have granted the hold to another meanwhile, so a holder
    /// asks them at once: it stops if a quorum can no longer confirm its
    /// epoch, and holds on under the same epoch if one does.
    pub fn suspected(&mut self) -> Vec<Output> {
        self.confirm()
    }

    /// Takes in that the link to `voter` closed: an answer that it owed is
    /// lost with it, and so is the pre-vote that the voter kept, waiting
    /// or named; the voter is asked again. The pre-vote of the attempt
    /// under way goes again over the next link, even to a voter that
    /// answered it: the voter ends it with the link that brought it, at
    /// whatever moment it learns of the close, and the attempt would count
    /// on a pre-vote that is gone. A grant round under way makes way at
    /// that voter nowhere, as at one that spoke again: no pre-vote of it
    /// is left there to wake it.
    pub fn link_closed(&mut self, voter: WorkerId) -> Vec<Output> {
        self.open.remove(&voter);
        let known = self.config.voters.binary_search(&voter).is_ok();
        let again = match &mut self.state {
            State::PreVote { round } => {
                round.waits.remove(&voter);
                // The answer went with the pre-vote: the one sent again
                // answers anew, or finds no way and counts the voter out.
                let again = known && round.answered(voter);
                if again {
                    round.yes.remove(&voter);
                }
                again
            }
            State::Grant { round, .. } => {
                round.waits.remove(&voter);
                round.spoke.insert(voter);
                false
            }
            _ => {
                if let Some(round) = self.round_mut() {
                    round.waits.remove(&voter);
                }
                false
            }
        };
        let mut out = match (again, self.request()) {
            (true, Some((_, request))) => vec![Output::Request(voter, request)],
            _ => self.ask([voter]),
        };
        out.extend(self.made_way_ends(voter));
        out
    }

    /// Takes in that `voter` is back, after a suspicion or a death, or that
    /// there may be a way to it again. A round under way asks it again if
    /// it did not reach it, and an unconfirmed holder every voter whose vote
    /// it lacks. A holder also asks one that missed the grant, which takes
    /// the confirm as that.
    pub fn voter_back(&mut self, voter: WorkerId) -> Vec<Output> {
        // A `back` to that member may find a way again: a claim of its hold
        // counts once more.
        self.lost_backs.remove(&voter);
        // A link to it opened: it counts in reach again, and so do the
        // voters that keep an epoch for it, as a claim may now reach it.
        let marked = self.unreleased.len();
        self.unreleased.retain(|&v, m| v != voter && *m != voter);
        if self.config.voters.binary_search(&voter).is_err() {
            let cleared = self.unreleased.len() < marked;
            return if cleared {
                self.counted_in_again()
            } else {
                Vec::new()
            };
        }
        if self.unreleased.len() < marked && !self.is_idle() {
            self.stalled = false;
        }
        // The next attempt counts it in reach, even one that starts after
        // a release or a hold under way now ends.
        self.unreached.remove(&voter);
        if let State::Holding {
            certificate,
            confirm: None,
            ..
        } = &self.state
        {
            let scheme = self.config.scheme;
            let mut votes = certificate.votes.iter();
            return match votes.any(|v| scheme.owner(&v.key) == voter) {
                true => Vec::new(),
                false => self.start_confirm(),
            };
        }
        if self.holding().is_some() {
            return self.ask_once_more();
        }
        // A release that a quorum took, whose request found no way to it,
        // goes again.
        let mut out = self.release_again(voter);
        if self.is_idle() {
            out.extend(self.unstall());
            return out;
        }
        let Some(round) = self.round_mut() else {
            return out;
        };
        let lost = round.lost.remove(&voter);
        if !round.answered(voter) {
            round.backed.insert(voter);
        }
        out.extend(self.ask(lost.then_some(voter)));
        out
    }

    /// The current round's request, to those of `voters` that have not
    /// answered it.
    pub(super) fn ask(&self, voters: impl IntoIterator<Item = WorkerId>) -> Vec<Output> {
        let Some((round, request)) = self.request() else {
            return Vec::new();
        };
        let known = |v: &WorkerId| self.config.voters.binary_search(v).is_ok();
        voters
            .into_iter()
            .filter(|v| known(v) && !round.answered(*v))
            .map(|v| Output::Request(v, request.clone()))
            .collect()
    }

    /// Whether the candidate releases, and so waits for voters that may
    /// never answer: a release sends its request again for good.
    pub fn waits_for_release(&self) -> bool {
        matches!(self.state, State::Releasing { .. })
    }

    /// Takes in which voters are out of reach, as membership says: those
    /// whose lifetimes have ended, and those that this member hears nothing
    /// of while too few others are left here to decide about them.
    ///
    /// If the voters in reach are fewer than a quorum, counting those that
    /// answered the round under way, then:
    ///
    /// - a release ends unfinished: the member is idle, and a voter that
    ///   comes back with a grant of the token for it is cleared as for any
    ///   member that holds nothing;
    /// - a handover becomes a release;
    /// - a holder stops at once ([`StopReason::OutOfReach`]): it is the one
    ///   cut off, and the voters on the other side may grant the hold to
    ///   another member soon. It waits for no request to fail first. A
    ///   round under way that a quorum answered already confirms it;
    /// - an attempt withdraws its pre-votes, and an idle candidate that
    ///   wants the hold asks again once enough voters are back in reach.
    pub fn voters_out_of_reach(&mut self, gone: BTreeSet<WorkerId>) -> Vec<Output> {
        if self.gone != gone {
            self.unreached.clear();
        }
        let made_way_ends = self.made_way_at.iter().any(|v| gone.contains(v));
        self.gone = gone;
        if made_way_ends {
            self.made_way_at.clear();
        }
        match self.state {
            State::Idle => return self.resume(),
            State::PreVote { .. } | State::Grant { .. } => return self.tally(false),
            _ => {}
        }
        if self.in_reach() >= self.config.quorum() {
            return Vec::new();
        }
        match self.state {
            State::Holding { token, .. } => self.stop(token, StopReason::OutOfReach),
            State::Releasing { .. } => self.release_failed(),
            _ => Vec::new(),
        }
    }

    /// How many voters answered the round under way or may still do: those
    /// in reach that were not proved to lie.
    fn in_reach(&self) -> usize {
        let none = BTreeSet::new();
        let yes = match &self.state {
            State::Releasing { round, .. }
            | State::Holding {
                confirm: Some(round),
                ..
            } => &round.yes,
            _ => &none,
        };
        let lied = self.liars();
        let voters = self.config.voters.iter();
        voters
            .filter(|v| yes.contains(v) || !(self.gone.contains(v) || lied.contains(v)))
            .count()
    }

    /// What a holder makes of a confirm round that has no quorum yet.
    ///
    /// - While its requests may still bring one, it waits for them.
    /// - Too many voters refused: it stops, superseded.
    /// - Otherwise it is unconfirmed, and waits for a voter to come back;
    ///   if those in reach are too few as well, it stops.
    pub(super) fn weigh(&mut self) -> Vec<Output> {
        let quorum = self.config.quorum();
        let lied = self.liars();
        let reach = self.in_reach();
        let voters = &self.config.voters;
        let State::Holding {
            token,
            unconfirmed,
            confirm: Some(round),
            ..
        } = &mut self.state
        else {
            return Vec::new();
        };
        let token = *token;
        let count = |may: &dyn Fn(&WorkerId) -> bool| {
            let open = |v: &&WorkerId| round.yes.contains(v) || (!lied.contains(v) && may(v));
            voters.iter().filter(open).count()
        };
        let refused = |v: &WorkerId| round.no.contains(v);
        let reason = if count(&|v| !refused(v) && !round.lost.contains(v)) >= quorum {
            return Vec::new();
        } else if count(&|v| !refused(v)) < quorum {
            StopReason::Superseded
        } else if reach < quorum {
            StopReason::OutOfReach
        } else if std::mem::replace(unconfirmed, true) {
            return Vec::new();
        } else {
            return vec![Output::Event(HoldEvent::Unconfirmed { token })];
        };
        self.stop(token, reason)
    }
}
