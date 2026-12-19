//! First sets, decided once: which workers first hold a register key, or
//! first vote on a hold.
//!
//! A **name** is a key or a hold. Every name belongs to one **part**, by its
//! hash ([`part_of`]), and each part has its own **deciders**: a few workers
//! that decide, by consensus, the first set of every name of the part. A
//! name's set may be any set the proposer picks, since it is agreed and not
//! computed: placement over the proposer's view is a suggestion.
//!
//! - **Deciders.** A part starts with the founder of the group as its only
//!   decider, under number 0. The deciders of number `v` agree on those of
//!   `v + 1`, and hand them their [`Table`]: what they decided, and every
//!   vote that only one of them may hold. So the majorities that decide a
//!   name always meet, whoever joined, left or was cut off in between.
//! - **[`Decision`]** finds a name's first set, or decides it: a round of
//!   Paxos among the deciders, whose value is the set.
//! - **[`Move`]** gives a part its next deciders: a round of Paxos whose
//!   value is the new deciders and the table. It freezes a majority, seals
//!   on a majority, and installs.
//! - **[`Recovery`]** gives a decider that lost its state, or missed an
//!   install, what it needs before it answers.
//! - **[`seats`]** chooses the deciders, so that no worker sits in many more
//!   parts than another.
//!
//! # Laws
//!
//! 1. **One set of deciders** per part and number.
//! 2. **One first set** per name, over all numbers.
//! 3. **No answer before recovery.** A decider that lost its state answers
//!    nothing until it has read enough others that every quorum that counted
//!    it holds one of them; a vote it gave before is void.
//! 4. **Views are hints.** Laws 1 to 3 hold whatever sets are proposed, for
//!    names and for deciders, and whichever deciders a worker starts from.
//! 5. **Progress.** An operation waits for a majority of the part's present
//!    deciders, and of the next ones while the part moves, and for no one
//!    else.
//! 6. **Bounded.** A decider keeps one entry per name ever used of its part.
//!    A name that was only asked for leaves nothing, and one that was only
//!    promised goes with the next move.
//!
//! # Why law 2 holds
//!
//! Let a set be decided among the deciders of `v` under ballot `b`. Every
//! larger ballot of `v` adopts it. A move freezes a majority of `v`, which
//! holds a decider that voted for the set *before* it froze, since a frozen
//! decider votes no more; so the merged table holds the set, under `b` or a
//! larger ballot. Every later round of the move adopts the seal with the
//! largest ballot, so one table is installed. A name that it lacks was not
//! decided among the deciders of `v`, and can't be any more.
//!
//! An installed table came through a decided move, so every entry of it is
//! decided, also one that had a single vote.
//!
//! Everything here is sans-IO: deciders and operations take messages and
//! return messages, and nothing reads a clock. A decider's state is stored
//! before a reply that follows from a change to it leaves ([`Durable`]).

use noxerve_placement::WorkerId;

use crate::Incarnation;
use crate::register::RequestId;

mod decider;
mod decision;
mod heard;
mod moving;
mod recovery;
pub mod seats;
mod table;

pub use decider::{Decider, DeciderInput, DeciderOutput, Durable, Held, Place, Seal};
pub use decision::{Decision, Outcome};
pub use moving::Move;
pub use recovery::Recovery;
pub use table::{Entry, Newest, Table, Vote};

/// One of the parts that the names of a group fall into.
pub type Part = u32;

/// A key or a hold, as bytes that tell the two apart and name the object.
pub type Name = Vec<u8>;

/// The part of `name` in a group of `parts` parts: its hash modulo their
/// number, so doubling the number splits each part `p` into `p` and
/// `p + parts`.
pub fn part_of(name: &[u8], parts: std::num::NonZeroU32) -> Part {
    let mut h = blake3::Hasher::new();
    h.update(b"noxerve parts v1");
    h.update(name);
    let mut first = [0u8; 8];
    first.copy_from_slice(&h.finalize().as_bytes()[..8]);
    let part = u64::from_be_bytes(first) % u64::from(parts.get());
    u32::try_from(part).unwrap_or_default()
}

/// The deciders of a part: who they are, and the how-manieth.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Deciders {
    /// Counts the moves of the part: 0 for the founder alone.
    pub number: u64,
    /// The workers, sorted, no duplicates.
    pub members: Vec<WorkerId>,
}

impl Deciders {
    /// The deciders that every part starts with.
    pub fn founding(founder: WorkerId) -> Self {
        Self {
            number: 0,
            members: vec![founder],
        }
    }

    /// The deciders `members` under `number`.
    pub fn new(number: u64, members: impl IntoIterator<Item = WorkerId>) -> Self {
        Self {
            number,
            members: sorted(members),
        }
    }

    /// Whether `worker` is one of them.
    pub fn holds(&self, worker: WorkerId) -> bool {
        self.members.binary_search(&worker).is_ok()
    }

    /// How many of them are a majority.
    pub fn majority(&self) -> usize {
        self.members.len() / 2 + 1
    }

    /// How many of them, other than one that lost its state, every majority
    /// holds one of.
    pub(crate) fn others_to_read(&self) -> usize {
        self.members.len() + 1 - self.majority()
    }
}

/// `workers` sorted, without duplicates.
pub(crate) fn sorted(workers: impl IntoIterator<Item = WorkerId>) -> Vec<WorkerId> {
    let set: std::collections::BTreeSet<_> = workers.into_iter().collect();
    set.into_iter().collect()
}

/// Orders the rounds of proposers: by round, then by who runs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ballot {
    /// Above every round its proposer saw; 0 for no ballot.
    pub round: u64,
    /// The proposer's worker.
    pub worker: WorkerId,
    /// That worker's incarnation.
    pub incarnation: Incarnation,
    /// The operation, numbered by its worker within the incarnation.
    pub op: u64,
}

/// A request to a decider. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Request {
    /// Matches the reply.
    pub id: RequestId,
    /// The deciders the sender knows, installed at some majority once. A
    /// decider that missed the install learns from it where to catch up.
    pub deciders: Deciders,
    /// What it asks.
    pub ask: Ask,
}

/// What a request asks of a decider.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ask {
    /// "What do you hold of this name?"
    Lookup {
        /// The name.
        name: Name,
    },
    /// "Vote for nothing below `ballot`, and tell me your last vote."
    Prepare {
        /// The name.
        name: Name,
        /// The round's ballot.
        ballot: Ballot,
    },
    /// "Vote for `set` as the first set."
    Accept {
        /// The name.
        name: Name,
        /// The round's ballot.
        ballot: Ballot,
        /// The set.
        set: Vec<WorkerId>,
    },
    /// "`first` is decided." With `newest`, also "the name's own set has
    /// moved to this one since", which is a hint.
    Learn {
        /// The name.
        name: Name,
        /// The decided first set.
        first: Vec<WorkerId>,
        /// The newest set the sender knows, unless it is the first.
        newest: Option<Newest>,
    },
    /// "Would you decide for this part?"
    Join {
        /// Nobody has room: take the seat all the same.
        must: bool,
    },
    /// "How far is a move of the part?" It changes nothing.
    Peek,
    /// "The part moves: decide nothing more, and give me your table."
    Freeze {
        /// The move's ballot.
        ballot: Ballot,
    },
    /// "Keep this as what the part moves to."
    Seal(Seal),
    /// "You decide for the part from now on, as one of `to`."
    Install {
        /// The next deciders.
        to: Deciders,
        /// What was decided before them.
        table: Table,
    },
    /// "A majority of `to` is installed: forget the part, but for them."
    Retire {
        /// The next deciders.
        to: Deciders,
    },
    /// "I lost my state: record that, and give me yours." The request id
    /// carries the incarnation it recovers in.
    Recover,
    /// "I missed the install: give me your state."
    Pull,
}

/// What a decider answers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// The name's first set is decided.
    First {
        /// The first set.
        first: Vec<WorkerId>,
        /// The newest set reported, unless it is the first.
        newest: Option<Newest>,
    },
    /// The decider knows of no decision: its last vote, if any.
    Open {
        /// The largest ballot it promised.
        promised: Ballot,
        /// Its last vote.
        vote: Option<Vote>,
    },
    /// The answer to [`Ask::Prepare`]: it promised; its last vote, if any.
    Promised(Option<Vote>),
    /// The answer to [`Ask::Accept`]: it voted.
    Accepted,
    /// The answer to [`Ask::Learn`] and [`Ask::Retire`].
    Noted,
    /// It promised a larger ballot.
    Rejected {
        /// That ballot.
        above: Ballot,
    },
    /// The part is moving: it decides nothing until the move is complete.
    Moving,
    /// The part moved on to these deciders.
    Moved(Deciders),
    /// It missed the install of the deciders that the request names.
    Behind,
    /// It lost its state and has not recovered yet.
    Recovering,
    /// The answer to [`Ask::Join`].
    Ready(bool),
    /// The answer to [`Ask::Peek`]: the ballots promised and sealed.
    Peeked {
        /// The largest ballot of a move that it promised.
        promised: Ballot,
        /// The ballot of its seal; zero for none.
        sealed: Ballot,
    },
    /// The answer to [`Ask::Freeze`].
    Frozen {
        /// Its table.
        table: Table,
        /// Its seal, if it sealed a move.
        sealed: Option<Seal>,
    },
    /// The answer to [`Ask::Seal`].
    Sealed,
    /// The answer to [`Ask::Install`].
    Installed,
    /// The answer to [`Ask::Recover`] and [`Ask::Pull`].
    State(Place),
}

/// A decider's reply. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reply {
    /// Matches the request.
    pub id: RequestId,
    /// The incarnation of the decider's worker.
    pub incarnation: Incarnation,
    /// The recoveries it recorded: the latest incarnation each decider
    /// recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
    /// The answer.
    pub answer: Answer,
}

/// Requests to send: (decider, request).
pub type Outgoing = Vec<(WorkerId, Request)>;

#[cfg(test)]
mod tests;
