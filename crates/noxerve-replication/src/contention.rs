//! Contention between the rounds of Paxos that the
//! [`register`](crate::register) runs. The [`epoch`](crate::epoch) counter,
//! whose numbers count its operations, orders its own by how long they have
//! contended.
//!
//! Two proposers whose rounds reject each other could outbid each other for
//! ever. They do not: proposers are ranked (by the ranking the caller gives,
//! from placement, then by worker id, incarnation and operation), and an
//! operation rejected for the ballot of a proposer ranked above it **waits**
//! for that round's outcome instead of bidding again. It queries the
//! replicas once per round of the caller's loop until a read quorum shows
//! the round's value stored, the round said to be over, or the ballot
//! passed, and goes on after at most [`PATIENCE`] such polls in any case,
//! so a proposer that stopped holds nobody up for good. A round that ends
//! without storing under its ballot tells the replicas so in a notice they
//! keep in memory only; bidding after one is safe whether or not it is
//! true, so a notice lost costs only the wait. The highest-ranked proposer never waits, so one of
//! any set of contenders completes.
//!
//! Contention ends by rank, by counts of polls and by the replicas'
//! answers: nothing here reads a clock or draws a random backoff.

use noxerve_placement::WorkerId;

use crate::Incarnation;

/// How many polls an operation that waits for a higher-ranked proposer's
/// round makes before it goes on regardless.
pub const PATIENCE: u32 = 3;

/// A proposer of rounds: its worker, that worker's incarnation, and the
/// operation, for rungs whose rounds name one.
pub(crate) type Proposer = (WorkerId, Incarnation, u64);

/// The order in which proposers go.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Ranking(Vec<WorkerId>);

impl Ranking {
    /// Ranks proposers, highest first. Proposers left out rank below every
    /// one listed; ties go by worker id, incarnation and operation.
    pub(crate) fn new(ranking: Vec<WorkerId>) -> Self {
        Self(ranking)
    }

    /// The order in which proposers go: smaller first.
    fn precedence(&self, (worker, incarnation, op): Proposer) -> (usize, Proposer) {
        let rank = self
            .0
            .iter()
            .position(|&w| w == worker)
            .unwrap_or(usize::MAX);
        (rank, (worker, incarnation, op))
    }

    /// Whether `me` yields to a round of `other`: another proposer that
    /// goes before it.
    pub(crate) fn yields(&self, me: Proposer, other: Proposer) -> bool {
        other != me && self.precedence(other) < self.precedence(me)
    }
}

/// What a waiting operation does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Go on waiting: send the current poll again to the replicas that
    /// have not answered it.
    Wait,
    /// Poll again, in a new attempt.
    Poll,
    /// Stop waiting and bid: a round above everything seen.
    Bid,
}

/// A wait for the round of a proposer that goes first, under ballots `B`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Wait<B> {
    /// The round's ballot.
    ballot: B,
    /// Polls made so far that showed it unresolved.
    polls: u32,
    /// A read quorum answered the current poll, unresolved.
    polled: bool,
}

impl<B: Ord + Copy> Wait<B> {
    /// A wait for the round of `ballot`.
    pub(crate) fn new(ballot: B) -> Self {
        Self {
            ballot,
            polls: 0,
            polled: false,
        }
    }

    /// A read quorum answered the current poll: `stored` is the largest
    /// ballot under which a value was stored, or that a replica was told is
    /// over, among the answers, `promised` the largest promise, and
    /// `yields` says whether the operation yields to a round under a
    /// ballot. A newer round, not over, of a proposer that goes first:
    /// wait for that one, even if the round waited for is over. Otherwise
    /// the round is over, or a newer round passed it: bid.
    pub(crate) fn polled(&mut self, stored: B, promised: B, yields: impl Fn(&B) -> bool) -> Next {
        if promised > self.ballot && promised > stored && yields(&promised) {
            *self = Self {
                ballot: promised,
                polls: 0,
                polled: true,
            };
            return Next::Wait;
        }
        if stored >= self.ballot || promised > self.ballot {
            return Next::Bid;
        }
        self.polled = true;
        Next::Wait
    }

    /// The ballot of the round it waits for.
    pub(crate) fn ballot(&self) -> B {
        self.ballot
    }

    /// A poll showed that the round moved on: those before it no longer
    /// count.
    pub(crate) fn moved(&mut self) {
        self.polls = 0;
    }

    /// One round of the caller's loop has passed: once a poll was answered
    /// unresolved, poll again, and after [`PATIENCE`] such polls bid;
    /// until then, send the current poll again.
    pub(crate) fn tick(&mut self) -> Next {
        if !self.polled {
            return Next::Wait;
        }
        self.polls += 1;
        self.polled = false;
        if self.polls >= PATIENCE {
            Next::Bid
        } else {
            Next::Poll
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_ranked_proposer_never_yields() {
        let r = Ranking::new(vec![7, 3]);
        assert!(!r.yields((7, 1, 1), (3, 1, 1)));
        assert!(r.yields((3, 1, 1), (7, 1, 1)));
        // Proposers left out rank below every one listed, then by id.
        assert!(r.yields((1, 1, 1), (3, 1, 1)));
        assert!(r.yields((9, 1, 1), (1, 1, 1)));
        // Nobody yields to itself.
        assert!(!r.yields((9, 1, 1), (9, 1, 1)));
    }

    #[test]
    fn a_wait_ends_when_the_round_resolves_or_after_patience() {
        let mut w = Wait::new(5u64);
        assert_eq!(w.tick(), Next::Wait, "no answer yet");
        assert_eq!(w.polled(4, 5, |_| true), Next::Wait);
        assert_eq!(w.polled(5, 5, |_| true), Next::Bid, "it stored");
        // A newer round of a proposer that goes first: wait for it.
        assert_eq!(w.polled(4, 6, |_| true), Next::Wait);
        assert_eq!(w.polled(4, 7, |_| false), Next::Bid);
        // The round is over, but a newer one of a proposer that goes first
        // is not: wait for that one, until it is over too.
        let mut w = Wait::new(5u64);
        assert_eq!(w.polled(5, 6, |_| true), Next::Wait);
        assert_eq!(w.polled(5, 6, |_| true), Next::Wait);
        assert_eq!(w.polled(6, 6, |_| true), Next::Bid);
        assert_eq!(Wait::new(5u64).polled(7, 6, |_| true), Next::Bid);
        let mut w = Wait::new(5u64);
        for _ in 1..PATIENCE {
            assert_eq!(w.polled(4, 5, |_| true), Next::Wait);
            assert_eq!(w.tick(), Next::Poll);
        }
        assert_eq!(w.polled(4, 5, |_| true), Next::Wait);
        assert_eq!(w.tick(), Next::Bid);
    }
}
