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
//! Replicas keep the value with the largest tag. Any worker can run an
//! [`Operation`]:
//!
//! - **write**: ask a read quorum for its tags, then store the value with a
//!   tag larger than all of them on a write quorum;
//! - **read**: ask a read quorum for its values, take the one with the
//!   largest tag, and store it back on a write quorum before returning it, so
//!   no later read can return an older value. The write-back is skipped when
//!   a write quorum already reported that tag.
//!
//! Reads and writes are linearizable, and an operation completes as long as
//! a quorum of the replica set is up and messages eventually get through: a
//! register of `n` replicas tolerates `f = ⌊(n − 1) / 2⌋` failures with
//! majority quorums. No replica or client is special.
//!
//! # Epochs and fencing
//!
//! Every request carries the client's epoch: the epoch of the membership
//! view it used to find the replica set. A replica remembers the largest
//! epoch it has seen and answers a request with an older one with
//! [`Reply::Fenced`]. The client then adopts the newer epoch and repeats the
//! current phase in it, so a client working from an outdated view cannot
//! complete an operation. A query phase starts over; a store phase keeps its
//! tag, because some replicas may already hold the value and storing it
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
//!   tag larger than any they hold or promised. A replica that promised a
//!   ballot refuses every store with a smaller tag, so no write that the
//!   operation did not see can complete under it.
//! - **store**: compare the value with the largest tag among the promises
//!   with the expected one, and store the new value, or the value found if
//!   it differs, under the ballot on a write quorum. The write-back is
//!   skipped when a write quorum already reported that tag.
//!
//! A replica answers a store whose tag is below its promise with
//! [`Reply::Rejected`]. Reads then start over; ABD writes pick their tags
//! above the promises their query saw, so only a compare-and-set that runs
//! at the same time rejects them. A write or a compare-and-set whose store
//! a quorum rejected ends in [`Outcome::Conflict`]: it may or may not have
//! taken effect, and is not repeated, since repeating it could make it take
//! effect twice.
//!
//! Everything here is sans-IO: replicas and operations take messages and
//! return messages. Timers are the caller's: when an operation has waited
//! long enough, the caller calls [`Operation::resend`], which sends the
//! current phase again to the replicas that have not answered.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use crate::{Error, Incarnation, Quorum, Stamp};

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
    /// Bumped each time the operation starts over after being fenced.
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
    },
}

/// A replica's reply. Provisional: the wire format is defined by the
/// protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply<V> {
    /// The answer to [`Request::Query`].
    Query {
        /// Matches the request.
        id: RequestId,
        /// The tag the replica holds.
        tag: Tag,
        /// The value the replica holds; `None` if never written.
        value: Option<V>,
        /// The largest ballot the replica promised.
        promised: Tag,
    },
    /// The answer to [`Request::Prepare`]: the replica promised the ballot.
    Promise {
        /// Matches the request.
        id: RequestId,
        /// The tag the replica holds.
        tag: Tag,
        /// The value the replica holds; `None` if never written.
        value: Option<V>,
    },
    /// The replica refuses a prepare whose ballot is not above what it
    /// holds or promised, or a store whose tag is below its promise.
    Rejected {
        /// Matches the request.
        id: RequestId,
        /// The larger of the tag it holds and the ballot it promised.
        above: Tag,
    },
    /// The answer to [`Request::Store`]: the replica now holds that tag or a
    /// newer one.
    Stored {
        /// Matches the request.
        id: RequestId,
    },
    /// The request's epoch is older than the replica's.
    Fenced {
        /// Matches the request.
        id: RequestId,
        /// The replica's epoch.
        epoch: u64,
    },
}

/// One replica of a register.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisterReplica<V> {
    epoch: u64,
    promised: Tag,
    tag: Tag,
    value: Option<V>,
}

impl<V: Clone> RegisterReplica<V> {
    /// An empty replica at epoch 0.
    pub fn new() -> Self {
        Self {
            epoch: 0,
            promised: Tag::default(),
            tag: Tag::default(),
            value: None,
        }
    }

    /// A replica with the state it had: from stable storage after a
    /// restart, for example.
    pub fn from_parts(epoch: u64, promised: Tag, tag: Tag, value: Option<V>) -> Self {
        Self {
            epoch,
            promised,
            tag,
            value,
        }
    }

    /// The largest ballot promised.
    pub fn promised(&self) -> Tag {
        self.promised
    }

    /// The largest epoch seen.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The tag held.
    pub fn tag(&self) -> Tag {
        self.tag
    }

    /// The value held.
    pub fn value(&self) -> Option<&V> {
        self.value.as_ref()
    }

    /// Handles a request and returns the reply to send back.
    pub fn handle(&mut self, request: Request<V>) -> Reply<V> {
        let (Request::Query { id, epoch }
        | Request::Prepare { id, epoch, .. }
        | Request::Store { id, epoch, .. }) = request;
        if epoch < self.epoch {
            return Reply::Fenced {
                id,
                epoch: self.epoch,
            };
        }
        self.epoch = epoch;
        match request {
            Request::Query { .. } => Reply::Query {
                id,
                tag: self.tag,
                value: self.value.clone(),
                promised: self.promised,
            },
            Request::Prepare { ballot, .. } => {
                if ballot > self.promised && ballot > self.tag {
                    self.promised = ballot;
                    Reply::Promise {
                        id,
                        tag: self.tag,
                        value: self.value.clone(),
                    }
                } else {
                    Reply::Rejected {
                        id,
                        above: self.promised.max(self.tag),
                    }
                }
            }
            // A store below the promise would let a write complete that
            // the promised compare-and-set did not see. The tag held
            // already is acknowledged again: it was stored before the
            // promise.
            Request::Store { tag, .. } if tag < self.promised && tag != self.tag => {
                Reply::Rejected {
                    id,
                    above: self.promised,
                }
            }
            // A tag names one write, so a store of the tag held already
            // carries the value held, and changes nothing.
            Request::Store { tag, value, .. } => {
                if tag > self.tag {
                    self.tag = tag;
                    self.value = value;
                }
                Reply::Stored { id }
            }
        }
    }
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
    /// A write completed with this tag.
    Written {
        /// The tag the value was stored with.
        tag: Tag,
    },
    /// A compare-and-set found the expected value and replaced it; the new
    /// value holds this tag.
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
    /// A write or a compare-and-set ran into other operations: a replica
    /// refused its store, and another value came after it before it could
    /// try again. It may or may not have taken effect.
    Conflict,
}

/// What an operation does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind<V> {
    Read,
    Write(V),
    Cas { expected: Option<V>, new: V },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Query,
    Prepare,
    Store,
    Done,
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
    /// Replicas that answered the current phase of this attempt.
    answered: BTreeSet<WorkerId>,
    /// The largest tag or promise any replica reported.
    above: Tag,
    /// The ballot of the current round of Paxos, and whether a
    /// compare-and-set's store swaps.
    ballot: Tag,
    swaps: bool,
    /// The tags under which the operation stored its own value (a write's,
    /// or a compare-and-set's new one).
    mine: Vec<Tag>,
    /// Largest tag and value seen in the query phase, and how many replicas
    /// reported that tag.
    max: (Tag, Option<V>),
    max_count: usize,
    /// What the store phase stores.
    store: (Tag, Option<V>),
    outcome: Option<Outcome<V>>,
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
            answered: BTreeSet::new(),
            above: Tag::default(),
            ballot: Tag::default(),
            swaps: false,
            mine: Vec::new(),
            max: (Tag::default(), None),
            max_count: 0,
            store: (Tag::default(), None),
            outcome: None,
        };
        let out = if cas { this.prepare() } else { this.resend() };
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

    /// The operation's number and current attempt.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// The epoch the operation runs at; it rises when the operation is fenced.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// How the operation ended, once it has.
    pub fn outcome(&self) -> Option<&Outcome<V>> {
        self.outcome.as_ref()
    }

    /// The requests of the current phase, for every replica that has not
    /// answered it yet. Call when replies are overdue; messages may be lost.
    pub fn resend(&self) -> Outgoing<V> {
        let request = match self.phase {
            Phase::Done => return Vec::new(),
            Phase::Query => Request::Query {
                id: self.id,
                epoch: self.epoch,
            },
            Phase::Prepare => Request::Prepare {
                id: self.id,
                epoch: self.epoch,
                ballot: self.ballot,
            },
            Phase::Store => Request::Store {
                id: self.id,
                epoch: self.epoch,
                tag: self.store.0,
                value: self.store.1.clone(),
            },
        };
        self.config
            .replicas
            .iter()
            .filter(|r| !self.answered.contains(r))
            .map(|&r| (r, request.clone()))
            .collect()
    }

    fn enter(&mut self, phase: Phase) -> Outgoing<V> {
        self.phase = phase;
        self.answered.clear();
        self.resend()
    }

    /// A tag larger than every tag and promise seen, at the current epoch
    /// or later, that names this operation.
    fn next_tag(&self) -> Tag {
        let max = self.max.0.max(self.above).stamp;
        Tag {
            stamp: Stamp {
                epoch: self.epoch.max(max.epoch),
                sequence: max.sequence + 1,
            },
            writer: self.client,
            incarnation: self.id.incarnation,
            op: self.id.op,
        }
    }

    /// Starts the query phase over, in a new attempt.
    fn query_again(&mut self) -> Outgoing<V> {
        self.id.attempt += 1;
        self.max = (Tag::default(), None);
        self.max_count = 0;
        self.enter(Phase::Query)
    }

    /// Starts a compare-and-set's prepare phase, in a new attempt, with a
    /// ballot above everything seen.
    fn prepare(&mut self) -> Outgoing<V> {
        self.ballot = self.next_tag();
        self.id.attempt += 1;
        self.max = (Tag::default(), None);
        self.max_count = 0;
        self.enter(Phase::Prepare)
    }

    /// Handles a reply from replica `from`. Returns the requests to send
    /// next. Replies from other replicas, to other requests or to an earlier
    /// phase are ignored.
    pub fn handle(&mut self, from: WorkerId, reply: Reply<V>) -> Outgoing<V> {
        let id = match &reply {
            Reply::Query { id, .. }
            | Reply::Promise { id, .. }
            | Reply::Rejected { id, .. }
            | Reply::Stored { id }
            | Reply::Fenced { id, .. } => *id,
        };
        if id != self.id
            || self.phase == Phase::Done
            || self.config.replicas.binary_search(&from).is_err()
            || self.answered.contains(&from)
        {
            return Vec::new();
        }
        match (self.phase, reply) {
            (_, Reply::Fenced { epoch, .. }) => {
                if epoch <= self.epoch {
                    return Vec::new();
                }
                // Repeat the current phase in the newer epoch. A query or a
                // prepare starts over. A store keeps its tag: some replicas
                // may already hold the value, and storing it again under a
                // new tag could make it reappear after a newer write.
                self.epoch = epoch;
                match self.phase {
                    Phase::Query => self.query_again(),
                    Phase::Prepare => self.prepare(),
                    _ => {
                        self.id.attempt += 1;
                        self.enter(self.phase)
                    }
                }
            }
            (
                Phase::Query,
                Reply::Query {
                    tag,
                    value,
                    promised,
                    ..
                },
            ) => {
                self.answered.insert(from);
                self.above = self.above.max(promised);
                self.see(tag, value);
                if self.answered.len() < self.config.quorum.read() {
                    return Vec::new();
                }
                match self.kind.clone() {
                    Kind::Write(value) => {
                        self.store = (self.next_tag(), Some(value));
                        self.mine.push(self.store.0);
                        self.enter(Phase::Store)
                    }
                    _ if self.max_count >= self.config.quorum.write() => {
                        // A write quorum already holds this tag.
                        self.finish();
                        Vec::new()
                    }
                    _ => {
                        self.store = self.max.clone();
                        self.enter(Phase::Store)
                    }
                }
            }
            (Phase::Prepare, Reply::Promise { tag, value, .. }) => {
                self.answered.insert(from);
                self.see(tag, value);
                if self.answered.len() < self.config.quorum.read() {
                    return Vec::new();
                }
                self.decide()
            }
            // One rejection ends the phase: the replica will not change its
            // mind, and the others may be down for good. The operation
            // goes on as a round of Paxos, with a ballot above everything
            // seen.
            (Phase::Prepare | Phase::Store, Reply::Rejected { above, .. }) => {
                self.above = self.above.max(above);
                self.prepare()
            }
            (Phase::Store, Reply::Stored { .. }) => {
                self.answered.insert(from);
                if self.answered.len() >= self.config.quorum.write() {
                    self.finish();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Decides what to store under the ballot, once a read quorum promised
    /// it, from the value with the largest tag among the promises.
    fn decide(&mut self) -> Outgoing<V> {
        let found = self.max.0;
        let chosen = self.max_count >= self.config.quorum.write();
        // The operation stored its own value before, under the tags in
        // `mine`. If the value found is one of those, it is the
        // operation's own; if it is older than the first, none of them was
        // ever read, and the operation can start afresh. Anything else
        // means another operation came after one of its stores, which may
        // have been read: storing again could make it take effect twice.
        let own = self.mine.contains(&found);
        let fresh = self.mine.first().is_none_or(|&first| found < first);
        let value = match self.kind.clone() {
            Kind::Read if chosen => {
                self.finish();
                return Vec::new();
            }
            Kind::Read => self.max.1.clone(),
            Kind::Write(v) if own || fresh => Some(v),
            Kind::Cas { new, .. } if own => {
                self.swaps = true;
                Some(new)
            }
            Kind::Cas { expected, new } if fresh => {
                self.swaps = self.max.1 == expected;
                if self.swaps {
                    Some(new)
                } else if chosen {
                    self.finish();
                    return Vec::new();
                } else {
                    // Store the value found again under the ballot: a value
                    // that a minority holds might vanish, and the mismatch
                    // reported must stay true.
                    self.max.1.clone()
                }
            }
            _ => {
                self.phase = Phase::Done;
                self.outcome = Some(Outcome::Conflict);
                return Vec::new();
            }
        };
        let writes = matches!(self.kind, Kind::Write(_)) || self.swaps;
        if writes {
            self.mine.push(self.ballot);
        }
        self.store = (self.ballot, value);
        self.enter(Phase::Store)
    }

    /// Notes a tag and value a replica reported.
    fn see(&mut self, tag: Tag, value: Option<V>) {
        if tag > self.max.0 {
            self.max = (tag, value);
            self.max_count = 1;
        } else if tag == self.max.0 {
            self.max_count += 1;
        }
    }

    fn finish(&mut self) {
        self.phase = Phase::Done;
        self.outcome = Some(match &self.kind {
            Kind::Write(_) => Outcome::Written { tag: self.store.0 },
            Kind::Read => Outcome::Read {
                tag: self.max.0,
                value: self.max.1.clone(),
            },
            Kind::Cas { .. } if self.swaps => Outcome::Swapped { tag: self.store.0 },
            Kind::Cas { .. } => Outcome::Mismatch {
                tag: self.max.0,
                value: self.max.1.clone(),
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
        }
    }

    /// The client's epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Moves to a newer epoch, from a new view or from an operation that was
    /// fenced. Older epochs are ignored.
    pub fn observe_epoch(&mut self, epoch: u64) {
        self.epoch = self.epoch.max(epoch);
    }

    fn op(&mut self) -> u64 {
        self.next_op += 1;
        self.next_op
    }

    /// Starts a compare-and-set: `new` if the register holds `expected`.
    pub fn compare_and_set<V: Clone + PartialEq>(
        &mut self,
        expected: Option<V>,
        new: V,
    ) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        let client = (self.id, self.incarnation);
        Operation::compare_and_set(client, self.config.clone(), self.epoch, op, expected, new)
    }

    /// Starts a read.
    pub fn read<V: Clone + PartialEq>(&mut self) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        Operation::read(
            (self.id, self.incarnation),
            self.config.clone(),
            self.epoch,
            op,
        )
    }

    /// Starts a write of `value`.
    pub fn write<V: Clone + PartialEq>(&mut self, value: V) -> (Operation<V>, Outgoing<V>) {
        let op = self.op();
        Operation::write(
            (self.id, self.incarnation),
            self.config.clone(),
            self.epoch,
            op,
            value,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Delivers every request at once to the live replicas and every reply
    /// back, until the operation is done or stuck.
    fn run(
        op: &mut Operation<u32>,
        mut out: Outgoing<u32>,
        replicas: &mut [(WorkerId, RegisterReplica<u32>, bool)],
    ) {
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, req) in out {
                if let Some((_, r, true)) = replicas.iter_mut().find(|(id, _, _)| *id == to) {
                    let reply = r.handle(req);
                    next.extend(op.handle(to, reply));
                }
            }
            out = next;
        }
    }

    fn replicas(up: &[bool]) -> Vec<(WorkerId, RegisterReplica<u32>, bool)> {
        up.iter()
            .enumerate()
            .map(|(i, &up)| (i as WorkerId + 1, RegisterReplica::new(), up))
            .collect()
    }

    #[test]
    fn write_then_read_with_one_replica_down() {
        let mut rs = replicas(&[true, true, false]);
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut a = RegisterClient::new(10, 1, config.clone(), 1);
        let mut b = RegisterClient::new(20, 1, config, 1);

        let (mut w, out) = a.write(7);
        run(&mut w, out, &mut rs);
        let Some(Outcome::Written { tag }) = w.outcome().cloned() else {
            panic!("write did not finish")
        };
        assert_eq!(tag.writer, 10);
        assert_eq!(tag.stamp.sequence, 1);

        let (mut r, out) = b.read::<u32>();
        run(&mut r, out, &mut rs);
        assert_eq!(
            r.outcome(),
            Some(&Outcome::Read {
                tag,
                value: Some(7)
            })
        );
    }

    #[test]
    fn compare_and_set_swaps_only_the_expected_value() {
        let mut rs = replicas(&[true, true, false]);
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut a = RegisterClient::new(10, 1, config.clone(), 1);
        let mut b = RegisterClient::new(20, 1, config, 1);

        // Never written: `None` is expected.
        let (mut c, out) = a.compare_and_set(None, 1);
        run(&mut c, out, &mut rs);
        assert!(matches!(c.outcome(), Some(Outcome::Swapped { .. })));
        // Two from the same value: the first swaps, the second finds it.
        let (mut c1, out1) = a.compare_and_set(Some(1), 2);
        let (mut c2, out2) = b.compare_and_set(Some(1), 3);
        run(&mut c1, out1, &mut rs);
        run(&mut c2, out2, &mut rs);
        assert!(matches!(c1.outcome(), Some(Outcome::Swapped { .. })));
        assert!(matches!(
            c2.outcome(),
            Some(Outcome::Mismatch { value: Some(2), .. })
        ));
        let (mut r, out) = b.read::<u32>();
        run(&mut r, out, &mut rs);
        assert!(matches!(
            r.outcome(),
            Some(Outcome::Read { value: Some(2), .. })
        ));
    }

    #[test]
    fn a_promise_refuses_older_stores_and_reads_go_on() {
        let mut rs = replicas(&[true, true, true]);
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut a = RegisterClient::new(10, 1, config.clone(), 1);
        let mut b = RegisterClient::new(20, 1, config, 1);
        let (mut w, out) = a.write(5);
        run(&mut w, out, &mut rs);
        // A compare-and-set promises a large ballot and stops there.
        let ballot = Tag {
            stamp: Stamp {
                epoch: 1,
                sequence: 9,
            },
            writer: 20,
            ..Tag::default()
        };
        for (_, r, _) in &mut rs {
            let reply = r.handle(Request::Prepare {
                id: RequestId::default(),
                epoch: 1,
                ballot,
            });
            assert!(matches!(reply, Reply::Promise { .. }));
        }
        // A store under it is refused.
        let below = Tag {
            stamp: Stamp {
                epoch: 1,
                sequence: 3,
            },
            writer: 10,
            ..Tag::default()
        };
        let reply = rs[0].1.handle(Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag: below,
            value: Some(6),
        });
        assert!(matches!(reply, Reply::Rejected { above, .. } if above == ballot));
        // A write queries the promise and stores above it.
        let (mut w, out) = b.write(7);
        run(&mut w, out, &mut rs);
        assert!(matches!(w.outcome(), Some(Outcome::Written { tag }) if *tag > ballot));
        let (mut r, out) = a.read::<u32>();
        run(&mut r, out, &mut rs);
        assert!(matches!(
            r.outcome(),
            Some(Outcome::Read { value: Some(7), .. })
        ));
    }

    #[test]
    fn no_majority_no_progress() {
        let mut rs = replicas(&[true, false, false]);
        let mut c = RegisterClient::new(10, 1, Config::majority([1, 2, 3]).unwrap(), 1);
        let (mut w, out) = c.write(7);
        run(&mut w, out, &mut rs);
        assert_eq!(w.outcome(), None);
    }

    #[test]
    fn read_writes_back_a_value_held_by_a_minority() {
        let mut rs = replicas(&[true, true, true]);
        // Only replica 1 got the value.
        let tag = Tag {
            stamp: Stamp {
                epoch: 1,
                sequence: 1,
            },
            writer: 10,
            ..Tag::default()
        };
        rs[0].1.handle(Request::Store {
            id: RequestId::default(),
            epoch: 1,
            tag,
            value: Some(5),
        });
        let mut c = RegisterClient::new(20, 1, Config::majority([1, 2, 3]).unwrap(), 1);
        let (mut r, out) = c.read::<u32>();
        run(&mut r, out, &mut rs);
        assert_eq!(
            r.outcome(),
            Some(&Outcome::Read {
                tag,
                value: Some(5)
            })
        );
        let holding = rs.iter().filter(|(_, r, _)| r.tag() == tag).count();
        assert!(holding >= 2, "the read wrote the value back to a majority");
    }

    #[test]
    fn concurrent_writers_are_ordered_by_writer_id() {
        let mut r = RegisterReplica::new();
        let stamp = Stamp {
            epoch: 1,
            sequence: 1,
        };
        for (writer, value) in [(20, "b"), (10, "a")] {
            r.handle(Request::Store {
                id: RequestId::default(),
                epoch: 1,
                tag: Tag {
                    stamp,
                    writer,
                    ..Tag::default()
                },
                value: Some(value),
            });
        }
        assert_eq!(r.value(), Some(&"b"));
    }

    #[test]
    fn a_restarted_writer_never_reuses_a_tag() {
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut rs = replicas(&[true, true, true]);
        let (mut w, out) = RegisterClient::new(20, 7, config.clone(), 1).write(1);
        run(&mut w, out, &mut rs);
        // Writer 102 writes 149 and crashes once replica 1 alone took the
        // store.
        let mut before = RegisterClient::new(102, 0x5eed, config.clone(), 1);
        let (mut w, out) = before.write(149);
        let mut stores = Vec::new();
        for (to, request) in out {
            let i = rs.iter().position(|(id, _, _)| *id == to).unwrap();
            let reply = rs[i].1.handle(request);
            stores.extend(w.handle(to, reply));
        }
        let (to, store) = stores.into_iter().find(|(to, _)| *to == 1).unwrap();
        let Request::Store { tag: first, .. } = store else {
            panic!("{store:?}")
        };
        rs[0].1.handle(store);
        assert_eq!(to, 1);
        // It restarts under the same worker id, at a new incarnation, with no
        // memory of that store. Its query reaches replicas 2 and 3, which
        // missed it, so it picks the same stamp, and its operation number
        // starts over too; the incarnation keeps the tags apart.
        rs[0].2 = false;
        let mut after = RegisterClient::new(102, 0xb007, config.clone(), 1);
        let (mut w, out) = after.write(150);
        run(&mut w, out, &mut rs);
        let Some(Outcome::Written { tag: second }) = w.outcome().cloned() else {
            panic!("{:?}", w.outcome())
        };
        assert_eq!(
            (first.stamp, first.writer, first.op),
            (second.stamp, second.writer, second.op)
        );
        assert_ne!(first, second);
        // Every read returns the value of the larger tag, whichever replica
        // answers first, and every later read the same.
        rs[0].2 = true;
        let newest = if first > second { 149 } else { 150 };
        for order in [[1, 2, 3], [2, 1, 3], [3, 1, 2], [1, 3, 2]] {
            let mut copy = rs.clone();
            copy.sort_by_key(|(id, _, _)| order.iter().position(|o| o == id));
            let mut c = RegisterClient::new(30, 1, config.clone(), 1);
            for _ in 0..2 {
                let (mut r, out) = c.read::<u32>();
                run(&mut r, out, &mut copy);
                assert!(
                    matches!(r.outcome(), Some(Outcome::Read { value: Some(v), .. }) if *v == newest),
                    "{order:?}: {:?}",
                    r.outcome()
                );
            }
        }
    }

    #[test]
    fn a_reply_to_an_earlier_incarnation_is_ignored() {
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut rs = replicas(&[true, true, true]);
        // Brings a write to its store phase and returns its stores.
        let to_store = |w: &mut Operation<u32>, out: Outgoing<u32>, rs: &mut [_]| {
            let mut stores = Vec::new();
            for (to, request) in out {
                let reply = rs
                    .iter_mut()
                    .find(|(id, _, _): &&mut (WorkerId, RegisterReplica<u32>, bool)| *id == to)
                    .unwrap()
                    .1
                    .handle(request);
                stores.extend(w.handle(to, reply));
            }
            stores
        };
        // Worker 10 stores at replica 1 as its first operation, and
        // restarts before the reply arrives.
        let (mut w, out) = RegisterClient::new(10, 0xa, config.clone(), 1).write(5);
        let stores = to_store(&mut w, out, &mut rs);
        let late = rs[0].1.handle(stores[0].1.clone());
        assert!(matches!(late, Reply::Stored { .. }));
        // Its first operation after the restart reaches its store phase
        // and takes the late reply as nothing; it needs a majority of its
        // own.
        let (mut w, out) = RegisterClient::new(10, 0xb, config, 1).write(6);
        let stores = to_store(&mut w, out, &mut rs);
        assert!(!stores.is_empty());
        assert!(w.handle(1, late).is_empty());
        let (to, store) = stores.into_iter().find(|(to, _)| *to == 2).unwrap();
        let reply = rs[1].1.handle(store);
        w.handle(to, reply);
        assert_eq!(w.outcome(), None, "one replica holds the write");
    }

    #[test]
    fn stale_epoch_is_fenced_and_the_operation_starts_over() {
        let mut rs = replicas(&[true, true, true]);
        let config = Config::majority([1, 2, 3]).unwrap();
        // A client with a newer view writes first; the replicas learn epoch 2.
        let mut new = RegisterClient::new(10, 1, config.clone(), 2);
        let (mut w, out) = new.write(1);
        run(&mut w, out, &mut rs);
        assert!(rs.iter().all(|(_, r, _)| r.epoch() == 2));

        let mut old = RegisterClient::new(20, 1, config, 1);
        let (mut w, out) = old.write(2);
        assert_eq!(
            rs[0].1.handle(out[0].1.clone()),
            Reply::Fenced {
                id: w.id(),
                epoch: 2
            }
        );
        run(&mut w, out, &mut rs);
        assert_eq!(w.epoch(), 2);
        assert_eq!(w.id().attempt, 1);
        let Some(Outcome::Written { tag }) = w.outcome() else {
            panic!("write did not finish")
        };
        assert_eq!(tag.stamp.epoch, 2);
        old.observe_epoch(w.epoch());
        assert_eq!(old.epoch(), 2);
    }

    #[test]
    fn a_store_fenced_midway_keeps_its_tag() {
        let config = Config::majority([1, 2, 3]).unwrap();
        let mut c = RegisterClient::new(10, 1, config, 1);
        let (mut w, out) = c.write(9u32);
        let mut rs = replicas(&[true, true, true]);
        // Query phase at epoch 1.
        let mut stores = Vec::new();
        for (to, req) in out {
            let reply = rs[to as usize - 1].1.handle(req);
            stores.extend(w.handle(to, reply));
        }
        let tag = match &stores[0].1 {
            Request::Store { tag, .. } => *tag,
            other => panic!("expected a store, got {other:?}"),
        };
        // Replica 1 stores the value; then replicas 2 and 3 move to epoch 2.
        let (to, req) = stores[0].clone();
        let reply = rs[0].1.handle(req);
        assert!(w.handle(to, reply).is_empty());
        for r in &mut rs[1..] {
            r.1.handle(Request::<u32>::Query {
                id: RequestId::default(),
                epoch: 2,
            });
        }
        let (to, req) = stores[1].clone();
        let reply = rs[1].1.handle(req);
        let again = w.handle(to, reply);
        assert!(!again.is_empty());
        for (_, req) in &again {
            let Request::Store { tag: t, epoch, .. } = req else {
                panic!("expected a store, got {req:?}")
            };
            assert_eq!((*t, *epoch), (tag, 2));
        }
        run(&mut w, again, &mut rs);
        assert_eq!(w.outcome(), Some(&Outcome::Written { tag }));
    }

    #[test]
    fn config_checks_sizes() {
        assert_eq!(
            Config::new([1, 2, 3], Quorum::majority(5).unwrap()),
            Err(Error::WrongSize { replicas: 3, n: 5 })
        );
        assert_eq!(Config::majority([1, 2, 3]).unwrap().tolerated_failures(), 1);
        assert_eq!(Config::majority(1..=5).unwrap().tolerated_failures(), 2);
        assert_eq!(Config::majority(1..=4).unwrap().tolerated_failures(), 1);
    }
}
