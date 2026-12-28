//! State kind `register`: a multi-writer atomic register over a leaderless
//! quorum, following ABD (Attiya, Bar-Noy and Dolev, 1995).
//!
//! Every value carries a [`Tag`]: a [`Stamp`] (epoch, sequence), then the
//! writer's [`WorkerId`], its [`Incarnation`] and the number of the
//! operation that made the tag. The incarnation names one start of the
//! writer's process, and operations are numbered within an incarnation, so a
//! tag names one write: two writes never share a tag, even when the writer
//! restarts with no memory of the tags it used, or runs operations at the
//! same time. Request ids carry the same incarnation and operation number,
//! so a reply to an earlier lifetime of a client is never taken for a reply
//! to this one.
//! Replicas keep the value with the largest tag, and its **lineage**: the
//! tag under which the value was first stored (its origin; a value stored
//! again keeps it), then, if a round of Paxos made the value (below), the
//! lineage of the value that round replaced, at most [`LINEAGE`] tags in
//! all. Any worker can run an [`Operation`]:
//!
//! - **write**: ask a read quorum for its tags, then store the value with a
//!   tag larger than all of them on a write quorum;
//! - **read**: ask a read quorum for its values, take the one with the
//!   largest tag, and store it back on a write quorum before returning it, so
//!   no later read can return an older value. The write-back is skipped when
//!   a write quorum already reported that tag as its own.
//!
//! Reads and writes are linearizable, and an operation completes as long as
//! a quorum of the replica set is up and messages eventually get through: a
//! register of `n` replicas tolerates `f = ⌊(n − 1) / 2⌋` failures with
//! majority quorums. No replica or client is special.
//!
//! # The replica set is pinned
//!
//! Every request travels with the replica set its client uses for the key
//! (the caller passes it to [`RegisterReplica::handle`]). A replica takes
//! the set of the first request it answers as its **pin**, keeps it with its
//! state, and answers a request that names another set with
//! [`Answer::Pinned`] and its pin, changing nothing. A client counts such an
//! answer as a refusal; once so many replicas refused that the rest cannot
//! form a quorum, it ends its operation with [`Outcome::Pinned`], and the
//! caller runs it again on the pinned set ([`Operation::retarget`]). So
//! quorums are majorities of the one set the key's replicas are pinned to,
//! whatever view a client computes from: a client whose view has shrunk to a
//! minority cannot form a quorum of a smaller set of its own.
//!
//! # Growth
//!
//! A key first used while the group had fewer workers than its replica
//! count is pinned to a set smaller than that count. Its set grows by an
//! agreed step that its own replicas decide, a round of Paxos on the old set
//! `S` whose value is the move itself ([`Operation::grow`]):
//!
//! - **freeze**: a read quorum of `S` promises the step's ballot. A replica
//!   that promised a growth refuses every prepare and store of an ordinary
//!   operation ([`Answer::Moving`]), so nothing completes on `S` after a
//!   quorum froze;
//! - **seal**: the step asks a write quorum of `S` to seal the value with
//!   the largest tag among the promises, under its own tag, with the new set
//!   `T ⊇ S`. A replica that sealed keeps the seal as a record, as an
//!   acceptor of Paxos keeps the value it accepted, and answers nothing more
//!   on `S` but growths and recoveries. It is still a replica of `S`;
//! - **install**: the growth is **decided** once a write quorum of `S`
//!   sealed under one ballot. Only then does the step store the same value
//!   on the replicas of `T`, until a write quorum of `T` holds it
//!   ([`Request::Install`]).
//!
//! Only an install moves a replica to another set, and it clears everything
//! that belongs to the old one: the seal, the freeze and the promise.
//! Whatever of `S` arrives later finds a replica of `T` and changes nothing;
//! its answer, which names `T` as the set a growth reached
//! ([`Reply::from`]), tells a growth of `S` that the move is done. A seal
//! alone moves nothing: the growth it belongs to may never be decided.
//!
//! If a promise in the freeze quorum reports a seal record, the step adopts
//! the record with the largest ballot and completes it, as Paxos adopts the
//! value accepted under the largest ballot: once a write quorum of `S` is
//! sealed, every later step finds the record, so the value and the new set
//! are never chosen twice. A seal record overrides a tag above its own on a
//! replica that was not frozen: no operation of `S` can have completed with
//! such a tag, because its write quorum and the freeze quorum share a
//! replica, which either refused the store or could not promise.
//!
//! A replica of `T` that missed the install has answered nothing on `T`, so
//! it may start there from the state of any installed replica: an operation
//! that hears one installs on those that still name a smaller set
//! ([`Request::Install`] with `adopted`), and asks them again. An operation
//! that hears no installed replica goes back to the smaller set they name,
//! where a growth completes the move from the records.
//!
//! Growths that run at once do not outbid each other for ever. A sealed
//! replica shows its record to every growth, so one that hears of a
//! decision installs it, and bids no further. One that waits for another's
//! round **looks**, with a freeze of the zero ballot, which only reads, and
//! counts towards [`PATIENCE`] the looks in which no replica showed a
//! change: a round whose stores are slow is let finish, and one whose
//! proposer died is passed.
//!
//! A replica of a worker that was catching up when a growth added it holds
//! nothing and learns of the growth only from the pins it caught up on:
//! it **awaits** the install ([`RegisterDurable::awaiting`]). It answers
//! [`Answer::Awaiting`] to all but an install and a recovery, and an
//! operation counts that as a replica that missed the install. To a
//! recovery it answers the same, and so does a replica still pinned to a
//! smaller set: it holds nothing of the set that recovers. It must not
//! answer as a replica pinned to `T` that holds nothing: a read quorum of
//! such replicas, before the install reached a write quorum, would miss the
//! sealed value.
//!
//! # Epochs and fencing
//!
//! Every request carries the client's epoch. A replica remembers the largest
//! epoch it has seen and answers a request with an older one with
//! [`Answer::Fenced`]. The client then adopts the newer epoch and repeats
//! the current phase in it. A query phase starts over; a store phase keeps
//! its tag, because some replicas may already hold the value and storing it
//! under a second tag could make it reappear after a newer write. A tag
//! carries the epoch in which it was made, so a tag made in a later epoch is
//! larger than every tag made in an earlier one.
//!
//! # Compare-and-set
//!
//! A compare-and-set writes a new value only if the register holds the
//! expected one. That needs agreement, which ABD's reads and writes do not
//! give, so it runs as a round of single-value Paxos over the same
//! replicas, as in CASPaxos (Rystsov, 2018), with tags as ballots:
//!
//! - **prepare**: ask a read quorum to promise the operation's ballot, a
//!   tag larger than any they hold. A replica that promised a ballot refuses
//!   every store with a smaller tag, so no write that the operation did not
//!   see can complete under it. A replica promises a ballot it already
//!   promised again: a resent or duplicated prepare gets the same answer.
//! - **store**: compare the value with the largest tag among the promises
//!   with the expected one, and store the new value, or the value found if
//!   it differs, under the ballot on a write quorum. A new value's lineage
//!   is the ballot, then the lineage of the value found; the value found,
//!   stored again, keeps its own.
//!
//! A replica answers a store whose tag is below its promise with
//! [`Answer::Rejected`]. ABD writes pick their tags above the promises
//! their query saw, so only a compare-and-set that runs at the same time
//! rejects them. An operation that is rejected goes on as a round of Paxos
//! with a ballot above everything seen.
//!
//! # Contention
//!
//! Two operations that reject each other's rounds could outbid each other
//! for ever. They do not: proposers are ranked (by the ranking the caller
//! gives, [`Operation::set_ranking`], then by worker id, incarnation and
//! operation), and an operation rejected for the ballot of a proposer ranked
//! above it **waits** for that round's outcome instead of bidding again. It
//! queries the replicas once per [`Operation::tick`] until a read quorum
//! shows the round's value stored or the ballot passed, and goes on after at
//! most [`PATIENCE`] such polls in any case, so a proposer that stopped
//! holds nobody up for good. The highest-ranked proposer never waits, so
//! one of any set of contenders completes. Nothing here reads a clock: a
//! tick is one round of the caller's loop. The epoch counter's rounds
//! contend by the same rule ([`crate::epoch`]).
//!
//! # Outcomes under contention
//!
//! An operation whose store was rejected may already have taken effect: a
//! replica may hold its value, and another round may have found it. When
//! it prepares again, it decides from the value found and its lineage.
//! Paxos makes this sound: once one of the operation's values is chosen,
//! every value a round stores later under a ballot descends from it, so its
//! origin is in their lineages; and a lineage strictly decreases. The first
//! of these that holds decides:
//!
//! - the value found is older than every value the operation stored, or its
//!   lineage reaches a tag older than all of them before meeting one: none
//!   of them was ever chosen. It writes the value found back under its
//!   ballot (or its own value, if it decides to store one), so that its
//!   earlier values can never surface again, and decides against that
//!   value: a write stores its value, a compare-and-set compares;
//! - the lineage starts with one of its values: the value found is its own,
//!   and it stores it again under its ballot;
//! - the lineage meets one of its values further on: it took effect, and
//!   other operations then built on its value. It writes the value found
//!   back under its ballot, so that it is chosen, then reports that it took
//!   effect;
//! - otherwise the lineage ends above the operation's first store, at a
//!   value a write made (a write descends from nothing) or after
//!   [`LINEAGE`] tags: a write, or more than [`LINEAGE`] rounds that made
//!   new values, came since, and the operation cannot tell whether one of
//!   them built on its value. It ends in [`Outcome::Conflict`], "may or may
//!   not have taken effect", and is not repeated, since repeating it could
//!   make it take effect twice.
//!
//! A round decides afresh each time: a value it stored again on a minority
//! may be overtaken by a round that never saw it. A round that ends without
//! storing under its ballot, because a write quorum held the value found or
//! in a conflict, sends the replicas [`Request::Finished`], so that an
//! operation waiting for it goes on (see [`crate::contention`]).
//!
//! # Replicas that lose their state
//!
//! A replica that restarts without its state answers
//! [`Answer::Recovering`] until it has read the state of enough other
//! replicas that every quorum includes one of them ([`Recovery`]), as the
//! epoch counter's replicas do ([`crate::epoch`]). It then holds the value
//! with the largest tag it found as **adopted**: an operation does not count
//! an adopted copy towards a write quorum that holds a tag. Each replica it
//! asks records the recovery, and every reply names the replica's
//! incarnation and the recoveries it recorded, so an operation drops an
//! answer from an incarnation older than a recovery it learns of.
//!
//! Everything here is sans-IO: replicas and operations take messages and
//! return messages. Timers are the caller's: when an operation has waited
//! long enough, the caller calls [`Operation::tick`], which sends the
//! current phase again to the replicas that have not answered.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use crate::contention::{Next, Ranking, Wait};
use crate::sets::precedes;
use crate::{Error, Incarnation, Quorum, Stamp};

mod answers;
use answers::{Answers, Seen};

pub use crate::contention::PATIENCE;
pub use recovery::Recovery;

mod recovery;

/// The attempt number of an install that an operation sends to a replica
/// that missed a growth: no phase of an operation reaches it, so the reply
/// is never taken for an answer to a phase.
pub const REPAIR: u32 = u32::MAX;

/// The most tags a value's lineage keeps: an operation can tell whether it
/// took effect as long as fewer rounds than this made new values after its
/// first store.
pub const LINEAGE: usize = 8;

/// Orders register values: by stamp, then by writer, incarnation and
/// operation.
/// A tag names one write: equal tags carry equal values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag {
    /// Epoch of the operation that wrote it, and its sequence number.
    pub stamp: Stamp,
    /// The worker that wrote it. Breaks ties between equal stamps.
    pub writer: WorkerId,
    /// The writer's incarnation: names the start of its process that made
    /// the tag. Breaks ties between the writer's lifetimes.
    pub incarnation: Incarnation,
    /// The writer's operation that made the tag, numbered within the
    /// incarnation.
    /// Breaks ties between the writer's operations.
    pub op: u64,
}

/// Identifies a request of an operation, so replies can be matched. Unique
/// per client, across its restarts: a reply to a request of an earlier
/// lifetime of the client never matches a request of this one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId {
    /// The client's incarnation: names the start of its process.
    pub incarnation: Incarnation,
    /// The operation, numbered by its client within the incarnation.
    pub op: u64,
    /// Bumped each time the operation starts a phase over.
    pub attempt: u32,
}

/// A request from a client to a replica. Provisional: the wire format is
/// defined by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request<V> {
    /// "What tag and value do you hold?"
    Query {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
    },
    /// "What do you hold of the key, and in which set?" From a replica that
    /// lost its state, recovering in the incarnation `id.incarnation`: the
    /// replica asked records the recovery before it answers. It answers
    /// whatever set it belongs to: the one that recovers does not know its
    /// own.
    Recover {
        /// Matches the reply; carries the recovering replica's incarnation.
        id: RequestId,
    },
    /// "Promise not to store anything older than `ballot`, and tell me
    /// what you hold." The first phase of a compare-and-set.
    Prepare {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
        /// The ballot: the tag the operation will store under.
        ballot: Tag,
    },
    /// "Hold this value unless you hold a newer one."
    Store {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
        /// The value's tag.
        tag: Tag,
        /// The value; `None` writes back a register never written.
        value: Option<V>,
        /// The value's lineage: its origin, then the origins of the
        /// values it descends from, newest first.
        lineage: Vec<Tag>,
    },
    /// "Promise `ballot` for moving the key to the set `to`, and tell me
    /// what you hold": the first phase of a growth, sent for the old set.
    /// A replica that promised it refuses ordinary prepares and stores.
    Freeze {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
        /// The growth's ballot.
        ballot: Tag,
        /// The set the growth moves the key to, sorted.
        to: Vec<WorkerId>,
    },
    /// "Hold this value and move to `to`": the second phase of a growth,
    /// sent for the old set.
    Seal {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
        /// The growth's ballot.
        ballot: Tag,
        /// The new set, sorted.
        to: Vec<WorkerId>,
        /// The value's tag: the tag it was stored with, not the ballot.
        tag: Tag,
        /// The value; `None` for a register never written.
        value: Option<V>,
        /// The value's lineage.
        lineage: Vec<Tag>,
    },
    /// "The key's set is the one this request is sent for: hold this value
    /// in it." Sent by a growth once a write quorum of the old set is
    /// sealed, and by an operation that heard an installed replica of the
    /// set, to a replica of it that still names an older set.
    Install {
        /// Matches the reply.
        id: RequestId,
        /// The client's epoch.
        epoch: u64,
        /// The value's tag.
        tag: Tag,
        /// The value; `None` for a register never written.
        value: Option<V>,
        /// The value's lineage.
        lineage: Vec<Tag>,
        /// The value was read from an installed replica rather than sealed:
        /// the replica holds it as adopted, as after a recovery.
        adopted: bool,
        /// The set the new one grew from, sorted: what a replica of the new
        /// set that loses its state reads, if it finds nobody installed.
        from: Vec<WorkerId>,
    },
    /// "The round of `ballot` is over." A notice, not answered: the
    /// replica keeps the largest such ballot in memory only, if it is
    /// pinned to the set named, not recovering, and promised or holds that
    /// ballot or a newer one; an operation that waits for that round bids
    /// at its next poll.
    Finished {
        /// The request of the operation that ran the round.
        id: RequestId,
        /// The round's ballot.
        ballot: Tag,
    },
}

impl<V> Request<V> {
    /// The request's id.
    pub fn id(&self) -> RequestId {
        match self {
            Request::Query { id, .. }
            | Request::Recover { id }
            | Request::Prepare { id, .. }
            | Request::Store { id, .. }
            | Request::Freeze { id, .. }
            | Request::Seal { id, .. }
            | Request::Install { id, .. }
            | Request::Finished { id, .. } => *id,
        }
    }
}

/// What a replica answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer<V> {
    /// The answer to [`Request::Query`].
    Query {
        /// The tag the replica holds.
        tag: Tag,
        /// The value the replica holds; `None` if never written.
        value: Option<V>,
        /// The value's lineage, newest first.
        lineage: Vec<Tag>,
        /// Whether the replica took the value from others in a recovery.
        adopted: bool,
        /// The largest ballot the replica promised.
        promised: Tag,
        /// The largest ballot it was told is over ([`Request::Finished`]);
        /// kept in memory only.
        finished: Tag,
    },
    /// The answer to [`Request::Recover`]: all that the replica holds of
    /// the key, but for the recoveries, which the reply names. One that
    /// sealed a growth leaves out the value it held before: the sealed one
    /// is what counts.
    Record {
        /// Whether the replica knows what it answered before: false if it
        /// recovers itself. It then holds nothing, and counts for nothing,
        /// but names the set it learned.
        resolved: bool,
        /// What it holds.
        state: Box<RegisterDurable<V>>,
    },
    /// The answer to [`Request::Prepare`]: the replica promised the ballot.
    Promise {
        /// The tag the replica holds.
        tag: Tag,
        /// The value the replica holds; `None` if never written.
        value: Option<V>,
        /// The value's lineage, newest first.
        lineage: Vec<Tag>,
        /// Whether the replica took the value from others in a recovery.
        adopted: bool,
    },
    /// The replica refuses a prepare whose ballot is not above what it
    /// holds and at least what it promised, or a store whose tag is below
    /// its promise.
    Rejected {
        /// The larger of the tag it holds and the ballot it promised.
        above: Tag,
    },
    /// The answer to [`Request::Store`]: the replica now holds that tag or a
    /// newer one.
    Stored,
    /// The request's epoch is older than the replica's.
    Fenced {
        /// The replica's epoch.
        epoch: u64,
    },
    /// The request names another replica set than the one the replica is
    /// pinned to: the key's replicas are these.
    Pinned {
        /// The replica's pinned set, sorted.
        set: Vec<WorkerId>,
    },
    /// The replica lost its state and has not recovered yet: it counts as
    /// not having answered.
    Recovering,
    /// The replica promised a growth of the key to the set `to`, and refuses
    /// ordinary prepares and stores until the growth completes.
    Moving {
        /// The set the key moves to, sorted.
        to: Vec<WorkerId>,
    },
    /// The answer to [`Request::Freeze`], and to a [`Request::Seal`] it does
    /// not store, from a replica that sealed a growth of its set: its record
    /// of the seal.
    Sealed {
        /// The ballot the seal was stored under.
        ballot: Tag,
        /// The largest ballot of a growth of the old set it promised: a
        /// freeze's own ballot if it promised that one.
        promised: Tag,
        /// The set the key moved to, sorted.
        to: Vec<WorkerId>,
        /// The value sealed, its tag and lineage.
        tag: Tag,
        /// The value sealed.
        value: Option<V>,
        /// The value's lineage.
        lineage: Vec<Tag>,
        /// Whether the replica copied the record from others in a recovery.
        /// A growth completes a copied record like any other, but a copy is
        /// no vote: it does not count towards the quorum that decides.
        adopted: bool,
    },
    /// The replica was added to the key's set by a growth whose install it
    /// has not received: it holds nothing of that set yet.
    Awaiting,
}

/// A replica's reply. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply<V> {
    /// Matches the request.
    pub id: RequestId,
    /// The incarnation of the replica's worker.
    pub incarnation: Incarnation,
    /// The recoveries the replica recorded: for each replica that recovered
    /// from it, the latest incarnation it recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
    /// The set that the one the replica is pinned to grew from, sorted;
    /// empty for a key's first set. A set larger than an operation's, named
    /// by a replica that a growth brought there, is where the key is now.
    pub from: Vec<WorkerId>,
    /// The answer.
    pub answer: Answer<V>,
}

/// What a replica must keep on stable storage, and store before a reply
/// that follows from a change to it leaves.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RegisterDurable<V> {
    /// The largest epoch seen.
    pub epoch: u64,
    /// The largest ballot promised.
    pub promised: Tag,
    /// The tag of the value held.
    pub tag: Tag,
    /// The value held; `None` if never written.
    pub value: Option<V>,
    /// The lineage of the value held, newest first.
    pub lineage: Vec<Tag>,
    /// Whether the value was taken from other replicas in a recovery rather
    /// than stored by an operation. An operation does not count an adopted
    /// copy towards a write quorum that holds its tag.
    pub adopted: bool,
    /// The replica set the replica is pinned to, sorted; empty before the
    /// first request.
    pub set: Vec<WorkerId>,
    /// The recoveries recorded, sorted by worker: the latest incarnation
    /// each replica recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
    /// The set a growth whose ballot is `promised` moves the key to, if the
    /// promise is a growth's: the replica refuses ordinary prepares and
    /// stores meanwhile. Empty otherwise.
    pub moving: Vec<WorkerId>,
    /// The record of the growth of its set this replica sealed, if any: the
    /// replica then answers only growths and recoveries on the set.
    pub sealed: Option<Seal<V>>,
    /// The replica holds nothing yet, though a growth added it to the key's
    /// set: it was catching up when the install came. It answers every
    /// request with [`Answer::Awaiting`] until an install ends this.
    pub awaiting: bool,
    /// The set that a growth made `set` from, sorted: the replica was
    /// installed in `set`, or its worker learned it so as it caught up.
    /// Empty for a key's first set. A worker that catches up awaits an
    /// install only in a set that grew: a first set that names it was placed
    /// with it in the universe, and every quorum of it held, so far, a
    /// majority of replicas that answered without it.
    pub from: Vec<WorkerId>,
}

/// A replica's record of a growth of its set that it sealed: what a later
/// growth of the set adopts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Seal<V> {
    /// The ballot the seal was stored under.
    pub ballot: Tag,
    /// The set the key moves to, sorted.
    pub to: Vec<WorkerId>,
    /// The tag of the value sealed.
    pub tag: Tag,
    /// The value sealed.
    pub value: Option<V>,
    /// The value's lineage.
    pub lineage: Vec<Tag>,
    /// Whether the replica copied the record from others in a recovery
    /// rather than voted for it.
    pub adopted: bool,
}

impl<V: Clone> Seal<V> {
    /// The record, as a replica that promised `promised` shows it.
    fn answer(&self, promised: Tag) -> Answer<V> {
        Answer::Sealed {
            ballot: self.ballot,
            promised,
            to: self.to.clone(),
            tag: self.tag,
            value: self.value.clone(),
            lineage: self.lineage.clone(),
            adopted: self.adopted,
        }
    }
}

impl<V> Default for RegisterDurable<V> {
    fn default() -> Self {
        Self {
            epoch: 0,
            promised: Tag::default(),
            tag: Tag::default(),
            value: None,
            lineage: Vec::new(),
            adopted: false,
            set: Vec::new(),
            recovered: Vec::new(),
            moving: Vec::new(),
            sealed: None,
            awaiting: false,
            from: Vec::new(),
        }
    }
}

impl<V: Clone> RegisterDurable<V> {
    /// Records that `worker` recovered in `incarnation`, keeping the latest.
    fn record(&mut self, worker: WorkerId, incarnation: Incarnation) {
        match self.recovered.binary_search_by_key(&worker, |&(w, _)| w) {
            Ok(i) => self.recovered[i].1 = self.recovered[i].1.max(incarnation),
            Err(i) => self.recovered.insert(i, (worker, incarnation)),
        }
    }

    /// What a recovery reads: all but the recoveries, which the reply
    /// names, and, once it sealed a growth, but for the value it held
    /// before. A replica answers with that one no more, neither an operation
    /// nor a growth, and so a record holds one value at most.
    fn record_for_recovery(&self) -> Self
    where
        V: Clone,
    {
        let sealed = self.sealed.is_some();
        let (tag, value, lineage, adopted) = match sealed {
            true => Default::default(),
            false => (
                self.tag,
                self.value.clone(),
                self.lineage.clone(),
                self.adopted,
            ),
        };
        Self {
            tag,
            value,
            lineage,
            adopted,
            recovered: Vec::new(),
            epoch: self.epoch,
            promised: self.promised,
            set: self.set.clone(),
            moving: self.moving.clone(),
            sealed: self.sealed.clone(),
            awaiting: self.awaiting,
            from: self.from.clone(),
        }
    }

    /// Takes what another replica of the same set holds: the value with the
    /// larger tag, the larger promise (with the growth it belongs to), the
    /// seal under the larger ballot, the larger epoch, and every recovery
    /// recorded.
    fn join(&mut self, other: &RegisterDurable<V>) {
        if other.tag > self.tag {
            self.tag = other.tag;
            self.value = other.value.clone();
            self.lineage = other.lineage.clone();
            self.adopted = other.adopted;
        }
        if other.promised > self.promised {
            self.promised = other.promised;
            self.moving = other.moving.clone();
        }
        if other.sealed.as_ref().map(|s| s.ballot) > self.sealed.as_ref().map(|s| s.ballot) {
            self.sealed = other.sealed.clone();
        }
        self.epoch = self.epoch.max(other.epoch);
        for &(w, i) in &other.recovered {
            self.record(w, i);
        }
    }
}

/// One replica of a register.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterReplica<V> {
    incarnation: Incarnation,
    durable: RegisterDurable<V>,
    recovering: bool,
    /// While it recovers: the other sets that workers took for the key's
    /// first one.
    rivals: Vec<Vec<WorkerId>>,
    /// The largest ballot it was told is over: not stored.
    finished: Tag,
}

impl<V: Clone> Default for RegisterReplica<V> {
    fn default() -> Self {
        Self::new(0)
    }
}

impl<V: Clone> RegisterReplica<V> {
    /// An empty replica at epoch 0, on a worker at `incarnation`.
    pub fn new(incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable: RegisterDurable::default(),
            recovering: false,
            rivals: Vec::new(),
            finished: Tag::default(),
        }
    }

    /// A replica restarted, at `incarnation`, with the state it stored.
    pub fn from_durable(durable: RegisterDurable<V>, incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable,
            recovering: false,
            rivals: Vec::new(),
            finished: Tag::default(),
        }
    }

    /// A replica that lost its state, restarted at `incarnation`: it
    /// answers every request with [`Answer::Recovering`] until
    /// [`recover`](Self::recover).
    pub fn recovering(incarnation: Incarnation) -> Self {
        Self::recovering_from(RegisterDurable::default(), incarnation)
    }

    /// As [`recovering`](Self::recovering), with what it knows of the key
    /// all the same, `durable`: the set it learned, and recoveries recorded.
    pub fn recovering_from(durable: RegisterDurable<V>, incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable,
            recovering: true,
            rivals: Vec::new(),
            finished: Tag::default(),
        }
    }

    /// The replica of worker `me`, which caught up at `incarnation` and
    /// learned that the key is pinned to `set`, which grew from `from`
    /// (empty for a first set). `lost` says that the worker lost its state
    /// before this start.
    ///
    /// - One that lost its state recovers, member of the set or not: it may
    ///   have answered on a set that nobody told it of.
    /// - One that never had any is an empty replica of a first set it
    ///   belongs to, and awaits the install of one that grew. Outside the
    ///   set it holds nothing, and names the set.
    pub fn learned(
        me: WorkerId,
        set: &[WorkerId],
        from: &[WorkerId],
        lost: bool,
        incarnation: Incarnation,
    ) -> Self {
        let durable = RegisterDurable {
            set: set.to_vec(),
            from: from.to_vec(),
            awaiting: set.contains(&me) && !from.is_empty() && !lost,
            ..RegisterDurable::default()
        };
        match lost {
            true => Self::recovering_from(durable, incarnation),
            false => Self::from_durable(durable, incarnation),
        }
    }

    /// While it recovers, takes in that a worker said the key is on `set`,
    /// which grew from `from` (empty for a first set). Returns whether that
    /// was new.
    ///
    /// - Another first set is a rival: its [`Recovery`] reads that set as
    ///   well, to tell which of them the key was on.
    /// - A set that a growth decided takes the place of the first set and of
    ///   a narrower one: the old set may have no quorum left to ask.
    pub fn name(&mut self, set: &[WorkerId], from: &[WorkerId]) -> bool {
        let d = &mut self.durable;
        if !self.recovering || set.is_empty() || d.set == set {
            return false;
        }
        if !from.is_empty() {
            let wider = d.from.is_empty() || precedes(&d.set, set);
            if wider {
                d.set = set.to_vec();
                d.from = from.to_vec();
            }
            return wider;
        }
        let new = !self.rivals.iter().any(|r| r == set);
        if new {
            self.rivals.push(set.to_vec());
        }
        new
    }

    /// The sets given to [`name`](Self::name) so far. Store them with the
    /// state.
    pub fn rivals(&self) -> &[Vec<WorkerId>] {
        &self.rivals
    }

    /// The state to store.
    pub fn durable(&self) -> &RegisterDurable<V> {
        &self.durable
    }

    /// The largest ballot promised.
    pub fn promised(&self) -> Tag {
        self.durable.promised
    }

    /// The largest epoch seen.
    pub fn epoch(&self) -> u64 {
        self.durable.epoch
    }

    /// The largest ballot it was told is over.
    pub fn finished(&self) -> Tag {
        self.finished
    }

    /// The tag held.
    pub fn tag(&self) -> Tag {
        self.durable.tag
    }

    /// The value held.
    pub fn value(&self) -> Option<&V> {
        self.durable.value.as_ref()
    }

    /// The pinned replica set; empty before the first request.
    pub fn set(&self) -> &[WorkerId] {
        &self.durable.set
    }

    /// Whether the replica still waits to recover.
    pub fn is_recovering(&self) -> bool {
        self.recovering
    }

    /// Whether the replica may go over to another first set of the key, once
    /// a quorum belongs to that one ([`Recovery::confirm`]): it has no set,
    /// or is on a first set and holds no value and no seal of it.
    ///
    /// What it did on the set it leaves, it may have done: promised a
    /// ballot, or been counted in a first phase. An operation completes
    /// there only once a quorum stores its value, and none of those replicas
    /// leaves: each later quorum meets one that still has its value and its
    /// promise. Two sets never have a quorum each while the group keeps the
    /// rule for joins, so a set left for one that has a quorum never had
    /// one; a value or a seal tells the same without that rule. All of it is
    /// in the durable state, so a restart changes nothing.
    pub fn may_go_over(&self) -> bool {
        let d = &self.durable;
        let holds = d.tag != Tag::default() || d.sealed.is_some();
        !self.recovering && (d.set.is_empty() || (d.from.is_empty() && !d.awaiting && !holds))
    }

    /// Records that `worker` lost its state and started again at
    /// `incarnation`. Store the state before the next reply.
    pub fn record(&mut self, worker: WorkerId, incarnation: Incarnation) {
        self.durable.record(worker, incarnation);
    }

    /// Forgets the recoveries of the workers that `keep` refuses: those of
    /// no set that this replica may answer for. A quorum of a set counts its
    /// members' answers alone, so no other recovery matters to it, and what
    /// a key keeps is bounded by its sets and not by the group.
    pub fn limit_recoveries(&mut self, keep: impl Fn(WorkerId) -> bool) {
        self.durable.recovered.retain(|(w, _)| keep(*w));
    }

    /// The members of every set that this replica may answer for as it is.
    pub fn workers(&self) -> impl Iterator<Item = WorkerId> {
        let d = &self.durable;
        let sealed = d.sealed.iter().flat_map(|s| &s.to);
        (d.set.iter().chain(&d.from).chain(&d.moving).chain(sealed)).copied()
    }

    /// Raises the replica's epoch to `epoch`, so that requests of older
    /// epochs are fenced. Store the state before the next reply.
    pub fn raise_epoch(&mut self, epoch: u64) {
        self.durable.epoch = self.durable.epoch.max(epoch);
    }

    /// Ends recovery with what a [`Recovery`] read from the other replicas,
    /// and answers again. Store the state before answering.
    pub fn recover(&mut self, found: &RegisterDurable<V>) {
        let mut d = found.clone();
        d.epoch = d.epoch.max(self.durable.epoch);
        for &(w, i) in &self.durable.recovered {
            d.record(w, i);
        }
        // Whatever it holds now, this replica neither stored nor sealed it.
        d.adopted = d.tag != Tag::default();
        if let Some(seal) = &mut d.sealed {
            seal.adopted = true;
            d.promised = d.promised.max(seal.ballot);
            d.moving = seal.to.clone();
        }
        self.durable = d;
        self.recovering = false;
        self.rivals.clear();
    }

    /// Handles a request from worker `from`, sent for the replica set `set`
    /// (sorted; empty to claim none), and returns the reply, or `None` for
    /// a notice. If [`durable`](Self::durable) changed, store it before
    /// sending the reply.
    pub fn handle(
        &mut self,
        from: WorkerId,
        set: &[WorkerId],
        request: Request<V>,
    ) -> Option<Reply<V>> {
        if let Request::Finished { ballot, .. } = request {
            // A notice from another view, or of a ballot it never saw,
            // would have waiters bid against rounds that still run.
            let d = &self.durable;
            let pinned = set.is_empty() || d.set == set;
            if !self.recovering && pinned && ballot <= d.promised.max(d.tag) {
                self.finished = self.finished.max(ballot);
            }
            return None;
        }
        let id = request.id();
        let answer = self.answer(from, set, request);
        Some(Reply {
            id,
            incarnation: self.incarnation,
            recovered: self.durable.recovered.clone(),
            from: match self.recovering {
                true => Vec::new(),
                false => self.durable.from.clone(),
            },
            answer,
        })
    }

    fn answer(&mut self, from: WorkerId, set: &[WorkerId], request: Request<V>) -> Answer<V> {
        let finished = self.finished;
        let d = &mut self.durable;
        if let Request::Recover { id } = &request {
            d.record(from, id.incarnation);
            return Answer::Record {
                resolved: !self.recovering,
                state: Box::new(d.record_for_recovery()),
            };
        }
        if self.recovering {
            return Answer::Recovering;
        }
        let other = !set.is_empty() && !d.set.is_empty() && d.set != set;
        if let Request::Install {
            epoch,
            tag,
            value,
            lineage,
            adopted,
            from: grew_from,
            ..
        } = request
        {
            let value = (tag, value, lineage, adopted);
            return install(d, set, grew_from, epoch, value);
        }
        if d.awaiting {
            return Answer::Awaiting;
        }
        if other {
            return Answer::Pinned { set: d.set.clone() };
        }
        if !set.is_empty() && d.set.is_empty() {
            d.set = set.to_vec();
        }
        // A growth adds replicas; nothing moves a key to the set it has.
        if let Request::Freeze { to, .. } | Request::Seal { to, .. } = &request
            && !precedes(&d.set, to)
        {
            return Answer::Pinned { set: d.set.clone() };
        }
        let query = |d: &RegisterDurable<V>| Answer::Query {
            tag: d.tag,
            value: d.value.clone(),
            lineage: d.lineage.clone(),
            adopted: d.adopted,
            promised: d.promised,
            finished,
        };
        let epoch = match &request {
            Request::Recover { .. } => d.epoch,
            Request::Query { epoch, .. }
            | Request::Prepare { epoch, .. }
            | Request::Store { epoch, .. }
            | Request::Freeze { epoch, .. }
            | Request::Seal { epoch, .. }
            | Request::Install { epoch, .. } => *epoch,
            Request::Finished { .. } => unreachable!("a notice is not answered"),
        };
        if epoch < d.epoch {
            return Answer::Fenced { epoch: d.epoch };
        }
        d.epoch = epoch;
        match request {
            // The growth this replica sealed may be decided, and the new set
            // in use: no ordinary operation completes here any more, not
            // even a read.
            Request::Query { .. } | Request::Prepare { .. } | Request::Store { .. }
                if let Some(seal) = &d.sealed =>
            {
                Answer::Moving {
                    to: seal.to.clone(),
                }
            }
            Request::Recover { .. }
            | Request::Query { .. }
            | Request::Install { .. }
            | Request::Finished { .. } => query(d),
            // A replica frozen for a growth lets no ordinary operation
            // change anything: none can complete on the old set.
            Request::Prepare { .. } | Request::Store { .. } if !d.moving.is_empty() => {
                Answer::Moving {
                    to: d.moving.clone(),
                }
            }
            // An equal ballot is the same operation's (a tag names one
            // operation): a resent or duplicated prepare is promised again.
            Request::Prepare { ballot, .. } if ballot > d.tag && ballot >= d.promised => {
                d.promised = ballot;
                Answer::Promise {
                    tag: d.tag,
                    value: d.value.clone(),
                    lineage: d.lineage.clone(),
                    adopted: d.adopted,
                }
            }
            Request::Prepare { .. } => Answer::Rejected {
                above: d.promised.max(d.tag),
            },
            // A store below the promise would let a write complete that
            // the promised compare-and-set did not see. The tag held
            // already is acknowledged again if it was stored here, before
            // the promise; a copy adopted in a recovery was not, and the
            // promise may belong to a round that did not see it.
            Request::Store { tag, .. } if tag < d.promised && (tag != d.tag || d.adopted) => {
                Answer::Rejected { above: d.promised }
            }
            // A tag names one write, so a store of the tag held already
            // carries the value held; the replica now holds it as stored,
            // not adopted.
            Request::Store {
                tag,
                value,
                lineage,
                ..
            } => {
                if tag > d.tag {
                    d.tag = tag;
                    d.value = value;
                    d.lineage = lineage;
                    d.adopted = false;
                } else if tag == d.tag {
                    d.adopted = false;
                }
                Answer::Stored
            }
            // It shows its record whatever the ballot: the growth may be
            // decided, and then needs no ballot. The zero ballot, a look,
            // is never promised.
            Request::Freeze { ballot, .. } if let Some(seal) = &d.sealed => {
                d.promised = d.promised.max(ballot);
                seal.answer(d.promised)
            }
            // A growth's look: it reads, and promises nothing.
            Request::Freeze { ballot, .. } if ballot == Tag::default() => query(d),
            // A growth's promise is a prepare's, and also freezes.
            Request::Freeze { ballot, to, .. } if ballot > d.tag && ballot >= d.promised => {
                d.promised = ballot;
                d.moving = to;
                Answer::Promise {
                    tag: d.tag,
                    value: d.value.clone(),
                    lineage: d.lineage.clone(),
                    adopted: d.adopted,
                }
            }
            Request::Freeze { .. } => Answer::Rejected {
                above: d.promised.max(d.tag),
            },
            Request::Seal {
                ballot,
                to,
                tag,
                value,
                lineage,
                ..
            } if ballot >= d.promised => {
                d.promised = ballot;
                d.moving = to.clone();
                d.sealed = Some(Seal {
                    ballot,
                    to,
                    tag,
                    value,
                    lineage,
                    adopted: false,
                });
                Answer::Stored
            }
            Request::Seal { ballot, .. } => match &d.sealed {
                // The seal it voted for, sent again.
                Some(seal) if seal.ballot == ballot && !seal.adopted => Answer::Stored,
                Some(seal) => seal.answer(d.promised),
                None => Answer::Rejected { above: d.promised },
            },
        }
    }
}

/// Handles an install for the set `set`, which grew from `from`, with the
/// value's tag, the value, its lineage and whether it is adopted. A replica
/// of `set`, or of a set it grew into, keeps what it holds. One that awaits
/// the install, is pinned to a smaller set, or to none, belongs to `set`
/// from now on, with the value given; everything of the old set ends.
fn install<V: Clone>(
    d: &mut RegisterDurable<V>,
    set: &[WorkerId],
    from: Vec<WorkerId>,
    epoch: u64,
    (tag, value, lineage, adopted): (Tag, Option<V>, Vec<Tag>, bool),
) -> Answer<V> {
    d.epoch = d.epoch.max(epoch);
    if set.is_empty() {
        return Answer::Stored;
    }
    if !d.awaiting && d.set == set {
        // It took the set for the key's first one, and holds nothing of it
        // that a quorum stored before the install.
        if d.from.is_empty() && !from.is_empty() {
            d.from = from;
            if tag > d.tag {
                (d.tag, d.value, d.lineage, d.adopted) = (tag, value, lineage, adopted);
            }
        }
        return Answer::Stored;
    }
    if precedes(set, &d.set) {
        return Answer::Stored;
    }
    if !d.set.is_empty() && d.set != set && !precedes(&d.set, set) {
        return Answer::Pinned { set: d.set.clone() };
    }
    *d = RegisterDurable {
        epoch: d.epoch,
        tag,
        value,
        lineage,
        adopted,
        set: set.to_vec(),
        recovered: std::mem::take(&mut d.recovered),
        from,
        ..RegisterDurable::default()
    };
    Answer::Stored
}

/// A register's replica set and quorum sizes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Config {
    replicas: Vec<WorkerId>,
    quorum: Quorum,
}

impl Config {
    /// A replica set with the given quorums. The quorum's `n` must be the
    /// number of distinct replicas.
    pub fn new(
        replicas: impl IntoIterator<Item = WorkerId>,
        quorum: Quorum,
    ) -> Result<Self, Error> {
        let replicas: BTreeSet<_> = replicas.into_iter().collect();
        if replicas.len() != quorum.n() {
            return Err(Error::WrongSize {
                replicas: replicas.len(),
                n: quorum.n(),
            });
        }
        Ok(Self {
            replicas: replicas.into_iter().collect(),
            quorum,
        })
    }

    /// A replica set with majority quorums. Refuses an empty set.
    pub fn majority(replicas: impl IntoIterator<Item = WorkerId>) -> Result<Self, Error> {
        let replicas: BTreeSet<_> = replicas.into_iter().collect();
        let quorum = Quorum::majority(replicas.len())?;
        Ok(Self {
            replicas: replicas.into_iter().collect(),
            quorum,
        })
    }

    /// The replicas, sorted.
    pub fn replicas(&self) -> &[WorkerId] {
        &self.replicas
    }

    /// The quorum sizes.
    pub fn quorum(&self) -> Quorum {
        self.quorum
    }

    /// How many replicas may fail with operations still completing.
    pub fn tolerated_failures(&self) -> usize {
        self.quorum.n() - self.quorum.read().max(self.quorum.write())
    }
}

/// Requests to send: (replica, request).
pub type Outgoing<V> = Vec<(WorkerId, Request<V>)>;

/// How an operation ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome<V> {
    /// A read returned this value (`None`: never written) with this tag.
    Read {
        /// The value's tag.
        tag: Tag,
        /// The value read.
        value: Option<V>,
    },
    /// A write took effect: its value was stored with this tag.
    Written {
        /// The tag the value was stored with.
        tag: Tag,
    },
    /// A compare-and-set found the expected value and replaced it; the new
    /// value was stored with this tag.
    Swapped {
        /// The tag the new value was stored with.
        tag: Tag,
    },
    /// A compare-and-set found another value, and changed nothing.
    Mismatch {
        /// The value's tag.
        tag: Tag,
        /// The value found; `None`: never written.
        value: Option<V>,
    },
    /// A write or a compare-and-set stored its value on some replicas, and
    /// then found that two or more other operations had replaced values
    /// since; it cannot tell whether one of them built on its value. It may
    /// or may not have taken effect.
    Conflict,
    /// A replica named a larger set that a growth reached, or so many named
    /// another set for the key that the rest cannot form a quorum: run the
    /// operation again on that set ([`Operation::retarget`]).
    Pinned {
        /// The pinned replica set, sorted.
        set: Vec<WorkerId>,
    },
    /// Replicas are frozen for a growth of the key to `to`, and the rest
    /// cannot form a quorum, or did not for a round: complete the growth
    /// ([`Operation::grow`]) and run the operation again on the set it ends
    /// with.
    Moving {
        /// The set the growth moves the key to, sorted.
        to: Vec<WorkerId>,
    },
    /// A growth completed: the key's set is now `set`.
    Grown {
        /// The key's new set, sorted.
        set: Vec<WorkerId>,
    },
}

/// What an operation does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind<V> {
    Read,
    Write(V),
    Cas {
        expected: Option<V>,
        new: V,
    },
    /// Moves the key to the set `to`, a superset of the operation's.
    Grow {
        to: Vec<WorkerId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// A growth looks whether the workers of the new set are ready for it.
    Look,
    Query,
    Prepare,
    Store,
    /// Waits for a higher-ranked proposer's round, querying.
    Wait,
    /// A growth installs the sealed value on the new set.
    Install,
    Done,
}

/// Why a replica did not take part in the current phase.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Refusal {
    /// It is pinned to this set.
    Pinned(Vec<WorkerId>),
    /// It is frozen for a growth to this set.
    Moving(Vec<WorkerId>),
    /// It awaits the install of the set.
    Awaiting,
}

/// Where the replicas of an operation's set stand in its current phase:
/// [`Operation::standing`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// Those whose answer stands.
    pub answered: Vec<WorkerId>,
    /// Those that refused it, each with the other set it is pinned to.
    pub pinned: Vec<(WorkerId, Vec<WorkerId>)>,
    /// The others.
    pub quiet: Vec<WorkerId>,
}

/// What an installed replica holds: tag, value and lineage, and the set its
/// own grew from.
type Installed<V> = (Tag, Option<V>, Vec<Tag>, Vec<WorkerId>);

/// What the value found tells an operation of its own values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trace {
    /// None of them was ever chosen.
    Unseen,
    /// The value found is one of them.
    Own,
    /// The value found descends from the one with this origin.
    Took(Tag),
    /// The lineage ends before it tells.
    Unknown,
}

/// One read or write, run by a client: a state machine that takes replies
/// and returns requests.
#[derive(Clone, Debug)]
pub struct Operation<V> {
    client: WorkerId,
    config: Config,
    epoch: u64,
    id: RequestId,
    kind: Kind<V>,
    phase: Phase,
    answers: Answers<V>,
    /// The largest tag or promise any replica reported.
    above: Tag,
    /// The ballot of the current round of Paxos, and whether a
    /// compare-and-set's store swaps.
    ballot: Tag,
    swaps: bool,
    /// The tag of a value of this operation that another operation then
    /// replaced, when the current round stores again what replaced it: the
    /// operation took effect under it once that store completes.
    took: Option<Tag>,
    /// The tags under which the operation stored its own value (a write's,
    /// or a compare-and-set's new one), in increasing order: the origins of
    /// its values.
    mine: Vec<Tag>,
    /// The value with the largest tag found, with its lineage.
    found: (Tag, Option<V>, Vec<Tag>),
    /// What the store phase stores: tag, value and lineage.
    store: (Tag, Option<V>, Vec<Tag>),
    /// The order in which proposers go.
    ranking: Ranking,
    /// The round of a higher-ranked proposer it waits for.
    waiting: Option<Wait<Tag>>,
    /// What a growth's looks last showed of each replica of the old set: its
    /// promise, and the ballot it sealed under.
    looked: BTreeMap<WorkerId, (Tag, Option<Tag>)>,
    outcome: Option<Outcome<V>>,
    /// The replicas that refused the current phase, and why.
    refused: BTreeMap<WorkerId, Refusal>,
    /// The sets it ran on before this one.
    tried: BTreeSet<Vec<WorkerId>>,
    /// Replicas of the operation's set that hold nothing of it: they missed
    /// a growth's install. Each gets one, sent again every round until it
    /// answers, once an installed replica answered.
    lagging: BTreeSet<WorkerId>,
    /// What an installed replica of the set held, with the largest tag, and
    /// the set that one grew from.
    installed: Option<Installed<V>>,
    /// The workers that a growth adds and that answered its look with a
    /// state: all they answered before is known to them.
    ready: BTreeSet<WorkerId>,
    /// Those of them, and of the old set, that answered that they do not
    /// know their state yet.
    unready: BTreeSet<WorkerId>,
    /// Those of them that the caller said cannot answer: out of its view or
    /// its reach.
    away: BTreeSet<WorkerId>,
    /// Too few of the new set can be ready for a write quorum, or of the
    /// old set for a read quorum: enough of them said that they do not
    /// know their state, or are away.
    held_up: bool,
    /// The set a growth grows from, once it installs.
    grew_from: Vec<WorkerId>,
    /// The set a growth seals: its own target, or the one of a record it
    /// adopted.
    seal_to: Vec<WorkerId>,
}

impl<V: Clone + PartialEq> Operation<V> {
    fn start(
        client: (WorkerId, u64),
        config: Config,
        epoch: u64,
        op: u64,
        kind: Kind<V>,
    ) -> (Self, Outgoing<V>) {
        let cas = matches!(kind, Kind::Cas { .. });
        let grow = matches!(kind, Kind::Grow { .. });
        let (client, incarnation) = client;
        let mut this = Self {
            client,
            config,
            epoch,
            id: RequestId {
                incarnation,
                op,
                attempt: 0,
            },
            kind,
            phase: Phase::Query,
            answers: Answers {
                recovered: BTreeMap::new(),
                current: BTreeMap::new(),
                seals: BTreeMap::new(),
            },
            above: Tag::default(),
            ballot: Tag::default(),
            swaps: false,
            took: None,
            mine: Vec::new(),
            found: (Tag::default(), None, Vec::new()),
            store: (Tag::default(), None, Vec::new()),
            ranking: Ranking::default(),
            waiting: None,
            looked: BTreeMap::new(),
            outcome: None,
            refused: BTreeMap::new(),
            tried: BTreeSet::new(),
            lagging: BTreeSet::new(),
            installed: None,
            ready: BTreeSet::new(),
            unready: BTreeSet::new(),
            away: BTreeSet::new(),
            held_up: false,
            grew_from: Vec::new(),
            seal_to: Vec::new(),
        };
        let out = match this.arrived() {
            true => Vec::new(),
            false if grow => this.enter(Phase::Look),
            false if cas => this.prepare(),
            false => this.resend(),
        };
        (this, out)
    }

    /// Starts a read by `client` (its worker id and incarnation), as its
    /// operation number `op`, at `epoch`. Returns the operation and the
    /// requests to send.
    ///
    /// The incarnation must be new at each start of the client's process,
    /// and `op` must differ between the operations of one incarnation:
    /// together they keep the client's request ids and tags apart from those
    /// of its other operations, in this lifetime and in earlier ones.
    pub fn read(
        client: (WorkerId, u64),
        config: Config,
        epoch: u64,
        op: u64,
    ) -> (Self, Outgoing<V>) {
        Self::start(client, config, epoch, op, Kind::Read)
    }

    /// Starts a compare-and-set by `client` (its worker id and incarnation),
    /// as its operation number `op`, at `epoch`: stores `new` if the
    /// register holds `expected` (`None`: never written). Returns the
    /// operation and the requests to send. See [`read`](Self::read) for the
    /// incarnation and `op`.
    pub fn compare_and_set(
        client: (WorkerId, u64),
        config: Config,
        epoch: u64,
        op: u64,
        expected: Option<V>,
        new: V,
    ) -> (Self, Outgoing<V>) {
        Self::start(client, config, epoch, op, Kind::Cas { expected, new })
    }

    /// Starts a write of `value` by `client` (its worker id and
    /// incarnation), as its operation number `op`, at `epoch`. Returns the
    /// operation and the requests to send. See [`read`](Self::read) for the
    /// incarnation and `op`.
    pub fn write(
        client: (WorkerId, u64),
        config: Config,
        epoch: u64,
        op: u64,
        value: V,
    ) -> (Self, Outgoing<V>) {
        Self::start(client, config, epoch, op, Kind::Write(value))
    }

    /// Starts a growth by `client` (its worker id and incarnation), as its
    /// operation number `op`, at `epoch`: moves the key from the set of
    /// `config`, which its replicas are pinned to, to `to`, a superset of
    /// it. Returns the operation and the requests to send; it ends in
    /// [`Outcome::Grown`] with the new set, which is `to` unless it adopted
    /// a growth already sealed, or at once in [`Outcome::Pinned`] if `to`
    /// adds nothing to the set. See [`read`](Self::read) for the
    /// incarnation and `op`.
    pub fn grow(
        client: (WorkerId, u64),
        config: Config,
        epoch: u64,
        op: u64,
        to: Vec<WorkerId>,
    ) -> (Self, Outgoing<V>) {
        let mut to = to;
        to.sort_unstable();
        to.dedup();
        Self::start(client, config, epoch, op, Kind::Grow { to })
    }

    /// Runs an operation that ended in [`Outcome::Pinned`] or
    /// [`Outcome::Moving`] again, on `config`, at `epoch` or the
    /// operation's own if larger. What it stored before is kept in mind: if
    /// it stored anything, or is a compare-and-set, it goes on as a round of
    /// Paxos that tells from the value found whether its stores took
    /// effect. Does nothing to an operation that ended otherwise.
    pub fn retarget(&mut self, config: Config, epoch: u64) -> Outgoing<V> {
        if !matches!(
            self.outcome,
            Some(Outcome::Pinned { .. } | Outcome::Moving { .. })
        ) {
            return Vec::new();
        }
        let left = std::mem::replace(&mut self.config, config);
        self.tried.insert(left.replicas);
        self.epoch = self.epoch.max(epoch);
        self.outcome = None;
        self.lagging.clear();
        self.installed = None;
        self.answers.current.clear();
        // Every ballot names one value, whatever set it is used on.
        self.above = self.above.max(self.ballot).max(self.store.0);
        if self.arrived() {
            return Vec::new();
        }
        if self.mine.is_empty() && matches!(self.kind, Kind::Read | Kind::Write(_)) {
            self.waiting = None;
            self.id.attempt += 1;
            self.enter(Phase::Query)
        } else {
            self.prepare()
        }
    }

    /// Ranks proposers for this key, highest first: an operation rejected
    /// for the ballot of a proposer ranked above it waits for that round
    /// rather than bidding again. Proposers left out rank below every one
    /// listed; ties go by worker id, incarnation and operation.
    pub fn set_ranking(&mut self, ranking: Vec<WorkerId>) {
        self.ranking = Ranking::new(ranking);
    }

    /// The operation's number and current attempt.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// The epoch the operation runs at; it rises when the operation is fenced.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The replica set the operation runs on.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// How the operation ended, once it has.
    pub fn outcome(&self) -> Option<&Outcome<V>> {
        self.outcome.as_ref()
    }

    /// The set that the operation's own grew from, as an installed replica
    /// of it said; empty if none answered, as in a key's first set. An
    /// operation that completed on a set that grew heard a write quorum of
    /// installed replicas.
    pub fn grown_from(&self) -> &[WorkerId] {
        self.installed.as_ref().map_or(&[], |(.., from)| from)
    }

    /// Whether the operation waits for a higher-ranked proposer's round.
    pub fn is_waiting(&self) -> bool {
        self.phase == Phase::Wait
    }

    /// Whether a growth waits for the workers of the new set, too few of
    /// which know their state or can answer to hold it. It has changed
    /// nothing yet, so the old set serves the key as before, and the growth
    /// may be dropped.
    pub fn is_held_up(&self) -> bool {
        self.held_up && self.phase == Phase::Look
    }

    /// Takes `away` for the workers that cannot answer now, out of the
    /// caller's view or its reach: a growth that looks counts those it adds
    /// as unable to hold the new set, as it does those that said that they
    /// do not know their state. An event of the caller's view, not a round,
    /// tells it so.
    pub fn away(&mut self, away: impl IntoIterator<Item = WorkerId>) {
        let joins: Vec<WorkerId> = away.into_iter().filter(|&w| self.joins(w)).collect();
        if joins.is_empty() {
            return;
        }
        self.away.extend(joins);
        self.hold_up_if_short();
    }

    /// Holds a growth up once too few of its new set can be ready, or too
    /// few of its old set can answer its look: those that said that they
    /// do not know their state hold nothing yet.
    fn hold_up_if_short(&mut self) {
        if let Kind::Grow { to } = &self.kind {
            let unable = self.unready.union(&self.away).count();
            let able = to.len() - unable;
            let enough = Quorum::majority(to.len()).is_ok_and(|q| able >= q.write());
            let old = &self.config.replicas;
            let lost = old.iter().filter(|w| self.unready.contains(w)).count();
            let heard = Quorum::majority(old.len()).is_ok_and(|q| old.len() - lost >= q.read());
            self.held_up |= !enough || !heard;
        }
    }

    /// Ends a growth whose set is not a strict subset of the one it moves
    /// the key to: there is nothing to move.
    fn arrived(&mut self) -> bool {
        let mine = &self.config.replicas;
        let arrived = matches!(&self.kind, Kind::Grow { to } if !precedes(mine, to));
        if arrived {
            let set = mine.clone();
            self.go(Outcome::Pinned { set });
        }
        arrived
    }

    /// The ballot of its latest round of Paxos, if it prepared one.
    pub fn ballot(&self) -> Tag {
        self.ballot
    }

    /// The requests of the current phase, for every replica that has not
    /// answered it yet.
    pub fn resend(&self) -> Outgoing<V> {
        let Some(request) = self.request() else {
            return Vec::new();
        };
        let to = match (&self.kind, self.phase) {
            (Kind::Grow { to }, Phase::Look) => to,
            _ => &self.config.replicas,
        };
        let answered = |r: &WorkerId| {
            self.answers.current.contains_key(r)
                || self.refused.contains_key(r)
                || (self.phase == Phase::Look && self.ready.contains(r))
        };
        to.iter()
            .filter(|r| !answered(r))
            .map(|&r| (r, request.clone()))
            .collect()
    }

    /// The replicas of its set whose answer to the current phase stands,
    /// those that refused it naming another set they are pinned to, and the
    /// others.
    pub fn standing(&self) -> Standing {
        let replicas = &self.config.replicas;
        let answered = replicas
            .iter()
            .filter(|r| self.answers.current.contains_key(r));
        let pinned = self.refused.iter().filter_map(|(&r, why)| match why {
            Refusal::Pinned(set) => Some((r, set.clone())),
            _ => None,
        });
        let pinned: Vec<_> = pinned.collect();
        let quiet: Vec<WorkerId> = (replicas.iter())
            .filter(|r| {
                !self.answers.current.contains_key(r) && !pinned.iter().any(|(p, _)| p == *r)
            })
            .copied()
            .collect();
        Standing {
            answered: answered.copied().collect(),
            pinned,
            quiet,
        }
    }

    /// The request of the current phase.
    fn request(&self) -> Option<Request<V>> {
        Some(match self.phase {
            Phase::Done => return None,
            // A growth looks with a freeze of the zero ballot, which no
            // replica promises: a sealed one answers with its record.
            Phase::Look | Phase::Wait if let Kind::Grow { to } = &self.kind => Request::Freeze {
                id: self.id,
                epoch: self.epoch,
                ballot: Tag::default(),
                to: to.clone(),
            },
            Phase::Query | Phase::Look | Phase::Wait => Request::Query {
                id: self.id,
                epoch: self.epoch,
            },
            Phase::Prepare => match &self.kind {
                Kind::Grow { to } => Request::Freeze {
                    id: self.id,
                    epoch: self.epoch,
                    ballot: self.ballot,
                    to: to.clone(),
                },
                _ => Request::Prepare {
                    id: self.id,
                    epoch: self.epoch,
                    ballot: self.ballot,
                },
            },
            Phase::Store => match &self.kind {
                Kind::Grow { .. } => Request::Seal {
                    id: self.id,
                    epoch: self.epoch,
                    ballot: self.ballot,
                    to: self.seal_to.clone(),
                    tag: self.store.0,
                    value: self.store.1.clone(),
                    lineage: self.store.2.clone(),
                },
                _ => Request::Store {
                    id: self.id,
                    epoch: self.epoch,
                    tag: self.store.0,
                    value: self.store.1.clone(),
                    lineage: self.store.2.clone(),
                },
            },
            Phase::Install => Request::Install {
                id: self.id,
                epoch: self.epoch,
                tag: self.store.0,
                value: self.store.1.clone(),
                lineage: self.store.2.clone(),
                adopted: false,
                from: self.grew_from.clone(),
            },
        })
    }

    /// One round of the caller's loop has passed: messages may be lost, so
    /// the current phase goes again to the replicas that have not answered;
    /// an operation that waits for another proposer's round polls again,
    /// and goes on after [`PATIENCE`] polls that found it unresolved. An
    /// operation that replicas sent elsewhere no longer waits for those that
    /// have not answered. A round holds no growth up: only answers and
    /// [`away`](Self::away) do.
    pub fn tick(&mut self) -> Outgoing<V> {
        self.blocked(true);
        if self.phase == Phase::Done {
            return Vec::new();
        }
        let mut out = self.installs(None);
        out.extend(self.round());
        out
    }

    fn round(&mut self) -> Outgoing<V> {
        let next = match (self.phase, &mut self.waiting) {
            (Phase::Wait, Some(w)) => w.tick(),
            _ => Next::Wait,
        };
        match next {
            Next::Wait => self.resend(),
            Next::Poll => {
                self.id.attempt += 1;
                self.enter(Phase::Wait)
            }
            Next::Bid => self.prepare(),
        }
    }

    fn enter(&mut self, phase: Phase) -> Outgoing<V> {
        self.phase = phase;
        self.answers.current.clear();
        self.refused.clear();
        self.resend()
    }

    /// Replica `from` refused the current phase. Ends the operation if that
    /// says where the key is now, or once the replicas that have not refused
    /// cannot form the phase's quorum.
    fn refuse(&mut self, from: WorkerId, refusal: Refusal, grown: bool) -> Outgoing<V> {
        let mine = &self.config.replicas;
        match &refusal {
            Refusal::Pinned(set) if set.is_empty() || set == mine => return Vec::new(),
            // It was installed there, so the growth is decided, and no
            // operation completes on this set any more.
            Refusal::Pinned(set) if grown && precedes(mine, set) => {
                return self.go(Outcome::Pinned { set: set.clone() });
            }
            Refusal::Pinned(set) if !precedes(set, mine) => {}
            Refusal::Moving(_) => {}
            Refusal::Pinned(_) | Refusal::Awaiting => {
                self.lagging.insert(from);
                self.refused.insert(from, refusal);
                if self.installed.is_some() {
                    return self.installs(Some(from));
                }
                self.blocked(false);
                return Vec::new();
            }
        }
        self.refused.insert(from, refusal);
        self.blocked(false);
        Vec::new()
    }

    fn go(&mut self, outcome: Outcome<V>) -> Outgoing<V> {
        self.outcome = Some(outcome);
        self.phase = Phase::Done;
        Vec::new()
    }

    /// Ends the operation once the replicas that have not refused cannot
    /// form the current phase's quorum, and names the set to go to: a larger
    /// set; else the set of a growth under way; else, if only replicas that
    /// missed an install refused, the largest set they named, where a growth
    /// completes the move; else any set named. Replicas that this operation
    /// installs do not count as refusing.
    ///
    /// After a `round` without the quorum, replicas that froze, or that
    /// missed the install, are enough: the others may be down. So is one
    /// that names a set of another chain, if the operation has not been on
    /// that one: too few replicas may have taken the set it runs on, and
    /// the key is on the other. It goes there once, and then waits. Before,
    /// it waits for every replica if only those that missed the install
    /// refused, since one that has it may answer yet.
    fn blocked(&mut self, round: bool) {
        let quorum = match self.phase {
            Phase::Store | Phase::Install => self.config.quorum.write(),
            Phase::Done => return,
            _ => self.config.quorum.read(),
        };
        let n = self.config.replicas.len();
        let mending = |r: &WorkerId| self.installed.is_some() && self.lagging.contains(r);
        let refused = self.refused.keys().filter(|r| !mending(r)).count();
        let short = n - refused < quorum;
        let mine = &self.config.replicas;
        let moving = self.refused.values().find_map(|r| match r {
            Refusal::Moving(to) => Some(to.clone()),
            _ => None,
        });
        let named = || {
            self.refused.values().filter_map(|r| match r {
                Refusal::Pinned(set) => Some(set.clone()),
                _ => None,
            })
        };
        let new = |set: &Vec<WorkerId>| !precedes(set, mine) && !self.tried.contains(set);
        if !short && !(round && (moving.is_some() || named().any(|set| new(&set)))) {
            return;
        }
        let behind = self.refused.values().all(|r| match r {
            Refusal::Pinned(set) => precedes(set, mine),
            Refusal::Awaiting => true,
            Refusal::Moving(_) => false,
        });
        let outcome = if let Some(set) = named().find(|set| precedes(mine, set)) {
            Outcome::Pinned { set }
        } else if let Some(to) = moving {
            Outcome::Moving { to }
        } else {
            let all = self.refused.len() + self.answers.current.len() == n;
            if behind && !round && !all {
                return;
            }
            // Replicas that await an install name no set: the operation
            // waits for one that names where the growth came from.
            match named().filter(|set| short || new(set)).max_by_key(Vec::len) {
                Some(set) => Outcome::Pinned { set },
                None => return,
            }
        };
        self.go(outcome);
    }

    /// Takes in what an installed replica of the set holds, and installs it
    /// on those known to lag.
    fn heard_installed(&mut self, seen: &Seen<V>) -> Outgoing<V> {
        if seen.from.is_empty() {
            return Vec::new();
        }
        let first = self.installed.is_none();
        if self.installed.as_ref().is_none_or(|(t, ..)| seen.tag > *t) {
            let (value, lineage) = (seen.value.clone(), seen.lineage.clone());
            self.installed = Some((seen.tag, value, lineage, seen.from.clone()));
        }
        match first {
            true => self.installs(None),
            false => Vec::new(),
        }
    }

    /// Installs, on the replicas that lag (or on `one` of them), what an
    /// installed replica of the set holds. None of them has answered
    /// anything on the set, so each may start from any state of it.
    fn installs(&self, one: Option<WorkerId>) -> Outgoing<V> {
        let Some((tag, value, lineage, from)) = &self.installed else {
            return Vec::new();
        };
        // An attempt no phase reaches: a reply to the install never counts
        // as an answer to a phase.
        let id = RequestId {
            attempt: REPAIR,
            ..self.id
        };
        self.lagging
            .iter()
            .filter(|&&r| one.is_none_or(|o| o == r))
            .map(|&r| {
                (
                    r,
                    Request::Install {
                        id,
                        epoch: self.epoch,
                        tag: *tag,
                        value: value.clone(),
                        lineage: lineage.clone(),
                        adopted: true,
                        from: from.clone(),
                    },
                )
            })
            .collect()
    }

    /// Replica `from` answered an install of this operation: if it belongs
    /// to the set now, the current phase asks it again.
    fn installed_on(&mut self, from: WorkerId, answer: Answer<V>) -> Outgoing<V> {
        if answer != Answer::Stored || !self.lagging.remove(&from) {
            return Vec::new();
        }
        self.refused.remove(&from);
        if self.answers.current.contains_key(&from) {
            return Vec::new();
        }
        self.request().map(|q| (from, q)).into_iter().collect()
    }

    /// A tag larger than every tag and promise seen, at the current epoch
    /// or later, that names this operation.
    fn next_tag(&self) -> Tag {
        let max = self.above.stamp;
        Tag {
            stamp: Stamp {
                epoch: self.epoch.max(max.epoch),
                sequence: max.sequence.saturating_add(1),
            },
            writer: self.client,
            incarnation: self.id.incarnation,
            op: self.id.op,
        }
    }

    /// Starts a round of Paxos, in a new attempt, with a ballot above
    /// everything seen.
    fn prepare(&mut self) -> Outgoing<V> {
        self.ballot = self.next_tag();
        self.waiting = None;
        self.id.attempt += 1;
        self.enter(Phase::Prepare)
    }

    /// Whether this operation yields to the round of `ballot`.
    fn yields_to(&self, ballot: &Tag) -> bool {
        self.ranking.yields(
            (self.client, self.id.incarnation, self.id.op),
            (ballot.writer, ballot.incarnation, ballot.op),
        )
    }

    /// A phase was rejected for `above`: wait for that round if its
    /// proposer ranks above this one, else bid again.
    fn rejected(&mut self, above: Tag) -> Outgoing<V> {
        self.above = self.above.max(above);
        if self.yields_to(&above) {
            return self.wait(above);
        }
        self.prepare()
    }

    /// Waits for the round of `ballot`.
    fn wait(&mut self, ballot: Tag) -> Outgoing<V> {
        self.waiting = Some(Wait::new(ballot));
        self.looked.clear();
        self.id.attempt += 1;
        self.enter(Phase::Wait)
    }

    /// Takes in that replica `from` sealed under `ballot`. Returns whether
    /// the growth is decided: a write quorum of the old set sealed under
    /// that ballot, so every later round could only choose the same move.
    fn voted(&mut self, from: WorkerId, incarnation: Incarnation, ballot: Tag) -> bool {
        let seals = &mut self.answers.seals;
        seals.insert(from, (incarnation, ballot));
        let same = seals.values().filter(|(_, b)| *b == ballot).count();
        same >= self.config.quorum.write()
    }

    /// The growth is decided: nothing completes on the old set any more.
    /// Installs what it sealed on the new set.
    fn install(&mut self) -> Outgoing<V> {
        let Ok(to) = Config::majority(self.seal_to.iter().copied()) else {
            return Vec::new();
        };
        self.grew_from = std::mem::replace(&mut self.config, to).replicas;
        self.waiting = None;
        self.lagging.clear();
        self.installed = None;
        self.id.attempt += 1;
        self.enter(Phase::Install)
    }

    /// A read quorum of the old set answered a growth's look, and shows no
    /// decision. Bids if the round it waits for stored its value, or is no
    /// round of a proposer that goes first; else goes on waiting, and
    /// counts the look only if it showed no change.
    fn undecided(&mut self, mut w: Wait<Tag>) -> Outgoing<V> {
        let current = self.answers.current.values();
        let stored = current.map(|s| s.tag).max().unwrap_or_default();
        let promised = self.answers.promised();
        let next = w.polled(stored, promised, |b| self.yields_to(b));
        if next == Next::Bid || !self.yields_to(&w.ballot()) {
            return self.prepare();
        }
        // Each replica is compared with itself only: which of them answered
        // a look says nothing about the round.
        let mut moved = false;
        for (&replica, seen) in &self.answers.current {
            let state = (seen.promised, seen.sealed.as_ref().map(|(b, _)| *b));
            let before = self.looked.insert(replica, state);
            moved |= before.is_some_and(|b| b != state);
        }
        if moved {
            w.moved();
        }
        self.waiting = Some(w);
        Vec::new()
    }

    /// Handles a reply from replica `from`. Returns the requests to send
    /// next. Replies from other replicas, to other requests or to an earlier
    /// phase are ignored, and so are answers from replicas still recovering
    /// and from an incarnation older than a recovery the operation learned
    /// of.
    pub fn handle(&mut self, from: WorkerId, reply: Reply<V>) -> Outgoing<V> {
        let repair = RequestId {
            attempt: REPAIR,
            ..self.id
        };
        if (reply.id != self.id && reply.id != repair)
            || self.phase == Phase::Done
            || !(self.config.replicas.binary_search(&from).is_ok() || self.joins(from))
        {
            return Vec::new();
        }
        if reply.id == repair {
            return match self.answers.learn(from, &reply) {
                true => self.installed_on(from, reply.answer),
                false => Vec::new(),
            };
        }
        if self.answers.current.contains_key(&from) || !self.answers.learn(from, &reply) {
            return Vec::new();
        }
        let quorum = self.config.quorum;
        let of = (reply.incarnation, reply.from);
        let out = self.answer_reply(from, of, reply.answer, quorum);
        if out.is_empty() {
            self.blocked(false);
        }
        out
    }

    fn answer_reply(
        &mut self,
        from: WorkerId,
        (incarnation, grew_from): (Incarnation, Vec<WorkerId>),
        answer: Answer<V>,
        quorum: Quorum,
    ) -> Outgoing<V> {
        let grown = !grew_from.is_empty();
        match (self.phase, answer) {
            (Phase::Look, Answer::Recovering)
                if self.joins(from) || self.config.replicas.binary_search(&from).is_ok() =>
            {
                self.unready.insert(from);
                self.hold_up_if_short();
                Vec::new()
            }
            (_, Answer::Recovering) => Vec::new(),
            (_, Answer::Fenced { epoch }) => {
                if epoch <= self.epoch {
                    return Vec::new();
                }
                // Repeat the current phase in the newer epoch. A query or a
                // prepare starts over. A store keeps its tag: some replicas
                // may already hold the value, and storing it again under a
                // new tag could make it reappear after a newer write. An
                // install is never fenced.
                self.epoch = epoch;
                match self.phase {
                    Phase::Prepare => self.prepare(),
                    phase => {
                        self.id.attempt += 1;
                        self.enter(phase)
                    }
                }
            }
            // A worker that the growth adds answered from a state: what it
            // answered before is known to it.
            (Phase::Look, answer) if self.joins(from) => match answer {
                Answer::Pinned { set } if grown && precedes(&self.config.replicas, &set) => {
                    self.go(Outcome::Pinned { set })
                }
                _ => {
                    self.ready.insert(from);
                    self.unready.remove(&from);
                    self.look_around()
                }
            },
            (_, Answer::Pinned { set }) => self.refuse(from, Refusal::Pinned(set), grown),
            (_, Answer::Moving { to }) => self.refuse(from, Refusal::Moving(to), grown),
            (_, Answer::Awaiting) => self.refuse(from, Refusal::Awaiting, grown),
            (Phase::Prepare | Phase::Store, Answer::Rejected { above }) => self.rejected(above),
            (
                Phase::Query | Phase::Look | Phase::Wait,
                Answer::Query {
                    tag,
                    value,
                    lineage,
                    adopted,
                    promised,
                    finished,
                },
            ) => {
                self.above = self.above.max(tag).max(promised);
                let seen = Seen {
                    incarnation,
                    tag,
                    value,
                    lineage,
                    adopted,
                    promised,
                    finished,
                    sealed: None,
                    from: grew_from,
                };
                let mut out = self.heard_installed(&seen);
                // A replica that sealed nothing answers a growth's look.
                if matches!(self.kind, Kind::Grow { .. }) {
                    out.extend(self.looks(from, seen));
                    return out;
                }
                self.answers.current.insert(from, seen);
                if self.answers.current.len() < quorum.read() {
                    return out;
                }
                out.extend(match self.phase {
                    Phase::Wait => self.polled(),
                    _ => self.queried(),
                });
                out
            }
            (
                Phase::Prepare,
                Answer::Promise {
                    tag,
                    value,
                    lineage,
                    adopted,
                },
            ) => {
                self.above = self.above.max(tag);
                let seen = Seen {
                    incarnation,
                    tag,
                    value,
                    lineage,
                    adopted,
                    promised: Tag::default(),
                    finished: Tag::default(),
                    sealed: None,
                    from: grew_from,
                };
                let mut out = self.heard_installed(&seen);
                self.answers.current.insert(from, seen);
                if self.answers.current.len() >= quorum.read() {
                    out.extend(self.decide());
                }
                out
            }
            (
                Phase::Look | Phase::Prepare | Phase::Store | Phase::Wait,
                Answer::Sealed {
                    ballot,
                    promised,
                    to,
                    tag,
                    value,
                    lineage,
                    adopted,
                },
            ) if matches!(self.kind, Kind::Grow { .. }) => {
                self.above = self.above.max(tag).max(ballot).max(promised);
                // A copied record is adopted like any other, but is no vote.
                if !adopted && self.voted(from, incarnation, ballot) {
                    self.seal_to = to;
                    self.store = (tag, value, lineage);
                    return self.install();
                }
                let seen = Seen {
                    incarnation,
                    tag,
                    value,
                    lineage,
                    adopted: false,
                    promised: promised.max(ballot),
                    finished: Tag::default(),
                    sealed: Some((ballot, to)),
                    from: grew_from,
                };
                let mut out = self.heard_installed(&seen);
                out.extend(match self.phase {
                    Phase::Look | Phase::Wait => self.looks(from, seen),
                    Phase::Prepare if promised == self.ballot => {
                        self.answers.current.insert(from, seen);
                        match self.answers.current.len() < quorum.read() {
                            true => Vec::new(),
                            false => self.decide(),
                        }
                    }
                    // Its answer to this round's freeze, once the quorum had
                    // promised: the round goes on.
                    Phase::Store if promised == self.ballot => Vec::new(),
                    // Another round passed this one: it looks at the whole
                    // old set before it bids, as that round may have decided
                    // the growth.
                    _ => self.wait(promised.max(ballot)),
                });
                out
            }
            (Phase::Store, Answer::Stored) => {
                self.answers.current.insert(from, Seen::stored(incarnation));
                if matches!(self.kind, Kind::Grow { .. }) {
                    return match self.voted(from, incarnation, self.ballot) {
                        true => self.install(),
                        false => Vec::new(),
                    };
                }
                if self.answers.current.len() < quorum.write() {
                    return Vec::new();
                }
                self.finish();
                Vec::new()
            }
            (Phase::Install, Answer::Stored) => {
                self.answers.current.insert(from, Seen::stored(incarnation));
                if self.answers.current.len() >= self.config.quorum.write() {
                    self.finish();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Whether `from` is a worker that the growth adds, and it looks for
    /// those now.
    fn joins(&self, from: WorkerId) -> bool {
        self.phase == Phase::Look
            && self.config.replicas.binary_search(&from).is_err()
            && matches!(&self.kind, Kind::Grow { to } if to.binary_search(&from).is_ok())
    }

    /// Bids once a write quorum of the new set is ready for it, so that the
    /// old set freezes only for a growth that can end: a worker that lost
    /// its state cannot hold the new set before it knows what it answered
    /// before. A growth of the old set that was sealed on one of its
    /// replicas is completed in any case: that one serves nothing else.
    fn look_around(&mut self) -> Outgoing<V> {
        let Kind::Grow { to } = &self.kind else {
            return Vec::new();
        };
        let old = &self.answers.current;
        if old.len() < self.config.quorum.read() {
            return Vec::new();
        }
        let enough =
            Quorum::majority(to.len()).is_ok_and(|q| old.len() + self.ready.len() >= q.write());
        if !enough && old.values().all(|s| s.sealed.is_none()) {
            return Vec::new();
        }
        // A round under way goes first if its proposer does, as when its
        // ballot rejects this one's.
        let promised = self.answers.promised();
        match promised > self.answers.found().0 && self.yields_to(&promised) {
            true => self.wait(promised),
            false => self.prepare(),
        }
    }

    /// Replica `from` answered a growth's look with `seen`.
    fn looks(&mut self, from: WorkerId, seen: Seen<V>) -> Outgoing<V> {
        self.answers.current.insert(from, seen);
        if self.phase == Phase::Look {
            return self.look_around();
        }
        if self.answers.current.len() < self.config.quorum.read() {
            return Vec::new();
        }
        match self.waiting {
            Some(w) => self.undecided(w),
            None => self.prepare(),
        }
    }

    /// A read quorum answered the query phase.
    fn queried(&mut self) -> Outgoing<V> {
        self.found = self.answers.found();
        let (tag, value, lineage) = self.found.clone();
        match self.kind.clone() {
            Kind::Write(v) => {
                // A write prepares no ballot: a value of another operation
                // may take effect between its query and its store, so it
                // descends from no value: its lineage is its own tag.
                let tag = self.next_tag();
                self.store = (tag, Some(v), vec![tag]);
                self.mine.push(tag);
                self.enter(Phase::Store)
            }
            _ if self.answers.held(tag) >= self.config.quorum.write() => {
                // A write quorum already holds this tag.
                self.finish();
                Vec::new()
            }
            _ => {
                self.store = (tag, value, lineage);
                self.enter(Phase::Store)
            }
        }
    }

    /// A read quorum answered a poll while the operation waits for another
    /// proposer's round.
    fn polled(&mut self) -> Outgoing<V> {
        let Some(mut w) = self.waiting else {
            return self.prepare();
        };
        let (tag, _, _) = self.answers.found();
        let over = tag.max(self.answers.finished());
        let promised = self.answers.promised();
        match w.polled(over, promised, |b| self.yields_to(b)) {
            // The round stored its value or said it is over, or a round of
            // a proposer that does not go first passed it: go on, and find
            // the value.
            Next::Bid => self.prepare(),
            _ => {
                self.waiting = Some(w);
                Vec::new()
            }
        }
    }

    /// Decides what to store under the ballot, once a read quorum promised
    /// it, from the value with the largest tag among the promises.
    fn decide(&mut self) -> Outgoing<V> {
        self.found = self.answers.found();
        if let Kind::Grow { to } = &self.kind {
            // A seal record in the quorum is completed as it is: the one
            // with the largest ballot, as Paxos adopts a value accepted.
            let record = self
                .answers
                .current
                .values()
                .filter_map(|s| s.sealed.as_ref().map(|(b, to)| (*b, to, s)))
                .filter(|(_, to, _)| precedes(&self.config.replicas, to))
                .max_by_key(|(b, _, _)| *b);
            if let Some((_, to, s)) = record {
                self.seal_to = to.clone();
                self.store = (s.tag, s.value.clone(), s.lineage.clone());
            } else {
                self.seal_to = to.clone();
                self.store = self.found.clone();
            }
            return self.enter(Phase::Store);
        }
        let (found, value, lineage) = self.found.clone();
        let chosen = self.answers.held(found) >= self.config.quorum.write();
        // Each round decides afresh: a round that stored only on a minority
        // may have been overtaken by one that never saw it.
        self.took = None;
        self.swaps = false;
        let trace = self.trace(found, &lineage);
        let own = trace == Trace::Own;
        let unseen = trace == Trace::Unseen;
        let took = match trace {
            Trace::Took(t) => Some(t),
            _ => None,
        };
        let based = took.is_some();
        match self.kind.clone() {
            Kind::Read if chosen => self.chosen(),
            Kind::Read => self.write_back(),
            Kind::Write(v) if own || unseen => self.store_own(Some(v)),
            Kind::Cas { new, .. } if own => {
                self.swaps = true;
                self.store_own(Some(new))
            }
            Kind::Write(_) | Kind::Cas { .. } if based => {
                self.took = took;
                self.write_back()
            }
            Kind::Cas { expected, new } if unseen => {
                self.swaps = value == expected;
                if self.swaps {
                    self.store_own(Some(new))
                } else if chosen && self.mine.is_empty() {
                    self.chosen()
                } else {
                    // Store the value found again under the ballot: a value
                    // that a minority holds might vanish, and the mismatch
                    // reported must stay true; and a value of the
                    // operation's own that a minority holds must never
                    // surface after it.
                    self.write_back()
                }
            }
            _ => {
                self.phase = Phase::Done;
                self.outcome = Some(Outcome::Conflict);
                self.notice()
            }
        }
    }

    /// Tells, from the value found, `found`, and its lineage, whether the
    /// operation's values took effect.
    ///
    /// The operation's values have the origins in `mine`, in increasing
    /// order. Once one of them is chosen, every value stored later under a
    /// ballot descends from it: the round that stores it finds, on a
    /// prepare quorum that meets the write quorum holding it, that value or
    /// one that descends from it. So its origin is in their lineages, and,
    /// since a lineage strictly decreases, before any tag older than it. A
    /// value a write stored descends from nothing and ends the walk; so does
    /// a lineage cut to [`LINEAGE`] tags.
    fn trace(&self, found: Tag, lineage: &[Tag]) -> Trace {
        let Some(&first) = self.mine.first() else {
            return Trace::Unseen;
        };
        if found < first {
            return Trace::Unseen;
        }
        for (i, t) in lineage.iter().enumerate() {
            if self.mine.contains(t) {
                return if i == 0 { Trace::Own } else { Trace::Took(*t) };
            }
            if *t < first {
                return Trace::Unseen;
            }
        }
        Trace::Unknown
    }

    /// The lineage of a new value stored under the ballot: the ballot, then
    /// the lineage of the value found, cut to [`LINEAGE`] tags. A register
    /// never written has an empty lineage and the zero tag as its origin.
    fn descent(&self) -> Vec<Tag> {
        let (found, _, lineage) = &self.found;
        let base = if lineage.is_empty() {
            std::slice::from_ref(found)
        } else {
            lineage
        };
        std::iter::once(self.ballot)
            .chain(base.iter().copied())
            .take(LINEAGE)
            .collect()
    }

    /// Stores the value found again, under the ballot, with its lineage.
    fn write_back(&mut self) -> Outgoing<V> {
        let (_, value, lineage) = self.found.clone();
        self.store = (self.ballot, value, lineage);
        self.enter(Phase::Store)
    }

    /// Ends with the value found, which a write quorum holds.
    fn chosen(&mut self) -> Outgoing<V> {
        self.finish();
        self.notice()
    }

    /// Tells the replicas that the round is over, which it ended without
    /// storing under its ballot: an operation that yielded to the ballot
    /// bids at its next poll instead of waiting out its patience. Nothing
    /// is stored for it; a notice lost leaves the waiter to its patience.
    fn notice(&self) -> Outgoing<V> {
        let (id, ballot) = (self.id, self.ballot);
        let notice = |&r| (r, Request::Finished { id, ballot });
        self.config.replicas.iter().map(notice).collect()
    }

    /// Stores the operation's own value under the ballot.
    fn store_own(&mut self, value: Option<V>) -> Outgoing<V> {
        self.mine.push(self.ballot);
        let lineage = self.descent();
        self.store = (self.ballot, value, lineage);
        self.enter(Phase::Store)
    }

    fn finish(&mut self) {
        self.phase = Phase::Done;
        let (tag, value, _) = self.found.clone();
        self.outcome = Some(match (&self.kind, self.took) {
            (Kind::Write(_), Some(took)) => Outcome::Written { tag: took },
            (Kind::Cas { .. }, Some(took)) => Outcome::Swapped { tag: took },
            (Kind::Write(_), None) => Outcome::Written { tag: self.store.0 },
            (Kind::Read, _) => Outcome::Read { tag, value },
            (Kind::Cas { .. }, None) if self.swaps => Outcome::Swapped { tag: self.store.0 },
            (Kind::Cas { .. }, None) => Outcome::Mismatch { tag, value },
            (Kind::Grow { .. }, _) => Outcome::Grown {
                set: self.config.replicas.clone(),
            },
        });
    }
}

/// A worker's handle on one register: its replica set, its current epoch,
/// and the numbering of its operations.
#[derive(Clone, Debug)]
pub struct RegisterClient {
    id: WorkerId,
    incarnation: Incarnation,
    config: Config,
    epoch: u64,
    next_op: u64,
    ranking: Vec<WorkerId>,
}

impl RegisterClient {
    /// A client on worker `id` for the register kept by `config`, at `epoch`.
    /// `incarnation` must be new at each start of the worker's process.
    pub fn new(id: WorkerId, incarnation: Incarnation, config: Config, epoch: u64) -> Self {
        Self {
            id,
            incarnation,
            config,
            epoch,
            next_op: 0,
            ranking: Vec::new(),
        }
    }

    /// Ranks proposers, highest first ([`Operation::set_ranking`]).
    pub fn with_ranking(mut self, ranking: Vec<WorkerId>) -> Self {
        self.ranking = ranking;
        self
    }

    /// The client's epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The replica set.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Moves to a newer epoch, from a new view or from an operation that was
    /// fenced. Older epochs are ignored.
    pub fn observe_epoch(&mut self, epoch: u64) {
        self.epoch = self.epoch.max(epoch);
    }

    /// Moves to the replica set the key's replicas are pinned to.
    pub fn repin(&mut self, config: Config) {
        self.config = config;
    }

    fn op(&mut self) -> u64 {
        self.next_op += 1;
        self.next_op
    }

    fn ranked<V: Clone + PartialEq>(
        &self,
        (mut op, out): (Operation<V>, Outgoing<V>),
    ) -> (Operation<V>, Outgoing<V>) {
        op.set_ranking(self.ranking.clone());
        (op, out)
    }

    /// Starts a compare-and-set: `new` if the register holds `expected`.
    pub fn compare_and_set<V: Clone + PartialEq>(
        &mut self,
        expected: Option<V>,
        new: V,
    ) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        let client = (self.id, self.incarnation);
        let config = self.config.clone();
        self.ranked(Operation::compare_and_set(
            client, config, self.epoch, op, expected, new,
        ))
    }

    /// Starts a read.
    pub fn read<V: Clone + PartialEq>(&mut self) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        let client = (self.id, self.incarnation);
        let config = self.config.clone();
        self.ranked(Operation::read(client, config, self.epoch, op))
    }

    /// Starts a write of `value`.
    pub fn write<V: Clone + PartialEq>(&mut self, value: V) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        let client = (self.id, self.incarnation);
        let config = self.config.clone();
        self.ranked(Operation::write(client, config, self.epoch, op, value))
    }

    /// Starts a growth of the key's set, this client's, to `to`
    /// ([`Operation::grow`]).
    pub fn grow<V: Clone + PartialEq>(&mut self, to: Vec<WorkerId>) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        let client = (self.id, self.incarnation);
        let config = self.config.clone();
        self.ranked(Operation::grow(client, config, self.epoch, op, to))
    }

    /// Starts the recovery of `replica`, this worker's, which lost its
    /// state.
    pub fn recover<V: Clone>(
        &mut self,
        replica: &RegisterReplica<V>,
        placed: &[WorkerId],
    ) -> (Recovery<V>, Outgoing<V>) {
        let op = self.op();
        Recovery::start(self.id, replica, placed, op)
    }
}

#[cfg(test)]
mod tests;
