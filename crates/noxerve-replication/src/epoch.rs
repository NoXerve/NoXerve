//! The epoch counter: a monotone counter held by a quorum of its replicas,
//! whose increments are unique and ordered in real time. It takes the place
//! of time wherever safety needs an order that every worker shares: a fence
//! that refuses older epochs needs no clock.
//!
//! An [`Epoch`] is a number, the worker that made it, that worker's
//! [`Incarnation`] and its operation, ordered in that order. So an epoch
//! names the one operation that may make it, or use it as a ballot. The
//! counter runs the machinery
//! of [`crate::register`] with epochs as ballots, as in CASPaxos: every
//! change of value is a round of single-value Paxos whose ballot is an
//! epoch, and a new value is the round's own ballot.
//!
//! - **read**: ask a read quorum what it accepted; the epoch accepted under
//!   the largest ballot is the counter's value. Unless a write quorum
//!   reported that same ballot, store the epoch again under its ballot on
//!   a write quorum before returning it (as ABD does).
//! - **increment**: ask a read quorum for its ballots and promises, then
//!   run a round under the ballot `(n + 1, me, my incarnation, my operation)`,
//!   where `n` is the largest number reported: prepare it on a read quorum, then
//!   store it on a write quorum as the new value.
//! - **compare-and-set** ([`EpochClient::advance_if`]): a round as above:
//!   if the counter holds `expected`, it moves to the round's ballot;
//!   otherwise nothing changes, and the epoch found is returned.
//!
//! A replica keeps its promise, and the epoch it accepted last with the
//! ballot it was accepted under. Its ballots never go back. It stores its
//! state durably before a reply that follows from a change to it leaves
//! ([`EpochDurable`]).
//!
//! # Replicas that lose their state
//!
//! A replica that restarts without its state answers
//! [`EpochAnswer::Recovering`] until it has read the epochs and promises of
//! enough other replicas that every quorum includes one of them
//! ([`Recovery`]). Each replica it asks records the incarnation it recovers
//! in, and every reply names the replica's incarnation and the recoveries it
//! recorded. An operation drops an answer from an incarnation older than a
//! recovery it learns of: the state behind that answer may be lost. So an
//! epoch stored on a quorum stays on a quorum, whichever replicas lose their
//! state, as long as fewer than a quorum lose it at once.
//!
//! # Laws
//!
//! 1. **Monotone.** A replica's accepted ballot and promise never
//!    decrease, restarts included, and neither does the counter's value.
//! 2. **Unique.** No two completed increments return the same epoch, and
//!    no two operations use the same ballot: an epoch names its operation,
//!    and the ballots of one operation grow. This holds as long as every
//!    start of a worker has an incarnation of its own.
//! 3. **Ordered in real time.** If an increment completes before another
//!    starts, the first returns a smaller epoch, with a smaller number.
//! 4. **Reads see completed increments.** A read that starts after an
//!    increment completed returns that epoch or a larger one.
//! 5. **Quorum only.** Only a side of a partition that holds a quorum of
//!    the replicas completes an increment or a read; epochs made on
//!    different sides at different times are still ordered.
//! 6. **Recovery.** A replica that lost its state answers nothing until it
//!    has read enough others to hold every completed epoch. A replica that
//!    restarts with its stored state goes on at once.
//! 7. **Fair.** While a quorum answers and no message is delayed for ever,
//!    every operation completes, also when the others never stop starting
//!    new ones: numbers only grow, so only finitely many operations go
//!    before it.
//!
//! # Contention
//!
//! Two operations whose rounds reject each other could outbid each other
//! for ever, and one whose worker is slow could be passed for ever. So the
//! operation that contends for longer goes first:
//!
//! - An operation counts from the largest number it saw when it began,
//!   `since`, and its rounds, `bids`. From its second round on it **claims**
//!   the counter: its prepares carry both, and a replica that promises one
//!   names the claim ([`Claim`]) in its answers until it promises a larger
//!   ballot.
//! - An operation that finds a claim that goes before its own waits. It
//!   polls once per [`EpochOp::tick`], until a write quorum accepted the
//!   claim's ballot or a larger one, or for [`Claim::patience`] polls, so
//!   that a worker that stopped holds nobody up for good.
//! - The `k`-th round of an operation takes a ballot `k²` above the largest
//!   number it saw, so that a worker whose messages are slow still gets
//!   above the rounds that start meanwhile.
//!
//! A replica answers as it would without claims: they order the rounds, and
//! no law but the last depends on them. An operation that nobody contends
//! with claims nothing, and sends no message more.
//!
//! A compare-and-set swaps only when the counter holds the expected epoch,
//! and at most one compare-and-set swaps from a given epoch. One that ends
//! in [`EpochOutcome::Conflict`] may or may not take effect, also later, as
//! an increment would.
//!
//! Everything here is sans-IO: replicas and operations take messages and
//! return messages, and nothing waits on a clock. The caller calls
//! [`EpochOp::tick`] once per round of its loop, which sends the current
//! phase again to the replicas that have not answered, and polls for the
//! round an operation waits for.

use noxerve_placement::WorkerId;

use crate::Incarnation;
use crate::register::{PATIENCE, RequestId};

mod operation;
mod recovery;
mod replica;

pub use operation::{EpochClient, EpochOp, EpochOutcome, Outgoing};
pub use recovery::Recovery;
pub use replica::{EpochDurable, EpochReplica};

/// One value of an epoch counter: a number, the worker that made it, that
/// worker's incarnation and the operation. Ordered by number, then maker,
/// then incarnation, then operation. The zero epoch is the counter's value
/// before any increment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch {
    /// Grows with every increment, not always by one: each one stores a
    /// number above every number it read.
    pub number: u64,
    /// The worker that made the epoch.
    pub maker: WorkerId,
    /// The maker's incarnation when it made the epoch.
    pub incarnation: Incarnation,
    /// The maker's operation that made it, numbered within the incarnation.
    pub op: u64,
}

impl Epoch {
    /// The value of a counter never incremented.
    pub const ZERO: Epoch = Epoch {
        number: 0,
        maker: 0,
        incarnation: 0,
        op: 0,
    };

    /// The epoch that operation `op` of `maker`, at `incarnation`, makes
    /// above `self`.
    pub fn next(self, maker: WorkerId, incarnation: Incarnation, op: u64) -> Epoch {
        Epoch {
            number: self.number.saturating_add(1),
            maker,
            incarnation,
            op,
        }
    }
}

/// The claim of an operation that another round passed: it goes before
/// every operation that began later. Claims have one order, the same for
/// every worker: by `since`, then by maker, incarnation and operation. How
/// long an operation has run is thus counted in epochs, not in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Claim {
    /// The ballot of its last round, which names the operation.
    pub ballot: Epoch,
    /// The largest number it had seen when it began.
    pub since: u64,
    /// The rounds it has started: one more than the times it was passed.
    pub bids: u64,
}

impl Claim {
    /// What claims are ordered by, smaller first.
    pub(crate) fn order(&self) -> (u64, WorkerId, Incarnation, u64) {
        (
            self.since,
            self.ballot.maker,
            self.ballot.incarnation,
            self.ballot.op,
        )
    }

    /// Whether this claim goes before `other`.
    pub fn precedes(&self, other: &Claim) -> bool {
        self.order() < other.order()
    }

    /// Whether an operation that keeps the rules can have made the claim: the
    /// ballot of its `k`-th round is at least `k²` above `since`. A claim
    /// that fails this is false, and nobody waits for it, so a false claim
    /// is waited for at most `√n + 1` polls, with `n` its ballot's number.
    pub fn is_possible(&self) -> bool {
        let (since, bids) = (u128::from(self.since), u128::from(self.bids));
        since + bids * bids <= u128::from(self.ballot.number)
    }

    /// How many polls an operation that comes after this claim waits for
    /// it: [`PATIENCE`], and one more for each time the claim was made
    /// again, so that a claimant that is slow, not gone, is waited for long
    /// enough in the end.
    pub fn patience(&self) -> u64 {
        u64::from(PATIENCE).saturating_add(self.bids.saturating_sub(2))
    }
}

/// A request to a replica. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EpochRequest {
    /// "What epoch do you hold, and what did you promise?"
    Query {
        /// Matches the reply.
        id: RequestId,
    },
    /// A query from a replica that lost its state, recovering in the
    /// incarnation `id.incarnation`: the replica asked records the
    /// recovery before it answers.
    Recover {
        /// Matches the reply; carries the recovering replica's incarnation.
        id: RequestId,
    },
    /// "Promise to store nothing below `ballot`, and tell me what you
    /// hold": the first phase of a round. From an operation's second round
    /// on, it makes a [`Claim`].
    Prepare {
        /// Matches the reply.
        id: RequestId,
        /// The ballot: the epoch the operation may store.
        ballot: Epoch,
        /// The largest number the operation had seen when it began.
        since: u64,
        /// The rounds the operation has started, with this one.
        bids: u64,
    },
    /// "Accept `epoch` under `ballot`": the second phase of a round. The
    /// ballot is the epoch itself for a new value, the round's ballot when
    /// a round stores an epoch it found, or the ballot an epoch was already
    /// accepted under when a read stores it again.
    Store {
        /// Matches the reply.
        id: RequestId,
        /// The epoch to accept.
        epoch: Epoch,
        /// The ballot the store is made under.
        ballot: Epoch,
    },
}

impl EpochRequest {
    /// The request's id.
    pub fn id(&self) -> RequestId {
        match *self {
            EpochRequest::Query { id }
            | EpochRequest::Recover { id }
            | EpochRequest::Prepare { id, .. }
            | EpochRequest::Store { id, .. } => id,
        }
    }
}

/// What a replica answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EpochAnswer {
    /// The answer to [`EpochRequest::Query`] and [`EpochRequest::Recover`].
    Query {
        /// The epoch the replica accepted last.
        epoch: Epoch,
        /// The ballot it accepted that epoch under.
        accepted: Epoch,
        /// Whether it took that epoch from other replicas when it
        /// recovered, rather than accepting it ([`EpochDurable::adopted`]).
        adopted: bool,
        /// The largest ballot it promised.
        promised: Epoch,
        /// The claim under that promise, also once the replica accepted
        /// under it.
        claim: Option<Claim>,
    },
    /// The answer to [`EpochRequest::Prepare`]: the replica promised.
    Promise {
        /// The epoch the replica accepted last.
        epoch: Epoch,
        /// The ballot it accepted that epoch under.
        accepted: Epoch,
        /// Whether it took that epoch from other replicas when it
        /// recovered.
        adopted: bool,
    },
    /// The replica refuses a prepare or a store whose ballot is below its
    /// promise.
    Rejected {
        /// The ballot it promised.
        above: Epoch,
        /// The claim under that promise, also once the replica accepted
        /// under it.
        claim: Option<Claim>,
    },
    /// The answer to [`EpochRequest::Store`]: the replica accepted the
    /// epoch under the ballot.
    Stored,
    /// The replica lost its state and has not recovered yet: it counts as
    /// not having answered.
    Recovering,
}

/// A replica's reply. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EpochReply {
    /// Matches the request.
    pub id: RequestId,
    /// The incarnation of the replica's worker.
    pub incarnation: Incarnation,
    /// The recoveries the replica recorded: for each replica that recovered
    /// from it, the latest incarnation it recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
    /// The answer.
    pub answer: EpochAnswer,
}

#[cfg(test)]
mod tests;
