//! The epoch counter: a monotone counter held by a quorum of its replicas,
//! whose increments are unique and ordered in real time. It takes the place
//! of time wherever safety needs an order that every worker shares: a fence
//! that refuses older epochs needs no clock.
//!
//! An [`Epoch`] is a number, the worker that made it and that worker's
//! [`Incarnation`], ordered in that order. The counter runs the machinery
//! of [`crate::register`] with epochs as ballots, as in CASPaxos: every
//! change of value is a round of single-value Paxos whose ballot is an
//! epoch, and a new value is the round's own ballot.
//!
//! - **read**: ask a read quorum what it accepted; the epoch accepted under
//!   the largest ballot is the counter's value. Unless a write quorum
//!   reported that same ballot, store the epoch again under its ballot on
//!   a write quorum before returning it (as ABD does).
//! - **increment**: ask a read quorum for its ballots and promises, then
//!   run a round under the ballot `(n + 1, me, my incarnation)`, where `n`
//!   is the largest number reported: prepare it on a read quorum, then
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
//! 2. **Unique.** No two completed increments return the same epoch. An
//!    epoch names its maker and the maker's incarnation, and a maker runs
//!    one operation that stores (an increment or a compare-and-set) on a
//!    counter at a time: its next one reads its last one, since read and
//!    write quorums intersect.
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
//!
//! # Contention
//!
//! Two operations whose rounds reject each other could outbid each other
//! for ever. They contend as the register's rounds do
//! ([`crate::register`]): an operation rejected for the ballot of a maker
//! ranked above it ([`EpochClient::with_ranking`], then by worker id and
//! incarnation) waits for that round, polling once per
//! [`EpochOp::tick`], until a read quorum shows the round's epoch accepted
//! or its ballot passed, or for at most
//! [`PATIENCE`](crate::register::PATIENCE) polls. The highest-ranked maker
//! never waits, so one of any set of contenders completes.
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

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::Incarnation;
use crate::contention::{Next, Proposer, Ranking, Wait};
use crate::register::{Config, RequestId};

/// One value of an epoch counter: a number, the worker that made it and
/// that worker's incarnation. Ordered by number, then maker, then
/// incarnation. The zero epoch is the counter's value before any increment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch {
    /// Counts the increments: each one stores a number above every number
    /// it read.
    pub number: u64,
    /// The worker that made the epoch.
    pub maker: WorkerId,
    /// The maker's incarnation when it made the epoch.
    pub incarnation: Incarnation,
}

impl Epoch {
    /// The value of a counter never incremented.
    pub const ZERO: Epoch = Epoch {
        number: 0,
        maker: 0,
        incarnation: 0,
    };

    /// The epoch that `maker`, at `incarnation`, makes above `self`.
    pub fn next(self, maker: WorkerId, incarnation: Incarnation) -> Epoch {
        Epoch {
            number: self.number.saturating_add(1),
            maker,
            incarnation,
        }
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
    /// hold": the first phase of a compare-and-set.
    Prepare {
        /// Matches the reply.
        id: RequestId,
        /// The ballot: the epoch the operation may store.
        ballot: Epoch,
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
    /// The replica refuses a prepare whose ballot is not above its promise,
    /// or a store under a ballot below it.
    Rejected {
        /// The ballot it promised.
        above: Epoch,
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

/// What a replica must keep on stable storage, and store before a reply
/// that follows from a change to it leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EpochDurable {
    /// The epoch accepted last.
    pub epoch: Epoch,
    /// The ballot `epoch` was accepted under: the largest one accepted.
    pub accepted: Epoch,
    /// Whether `epoch` was taken from other replicas in a recovery rather
    /// than accepted by this one. A replica that lost its state may have
    /// promised a ballot above `accepted` before, and answered that it had
    /// accepted nothing: an adopted epoch shows the operations a value that
    /// some replica accepted, but does not count as this replica's
    /// acceptance when an operation asks whether a write quorum holds it.
    pub adopted: bool,
    /// The largest ballot promised; never below `accepted`.
    pub promised: Epoch,
    /// The recoveries recorded, sorted by worker: the latest incarnation
    /// each replica recovered in.
    pub recovered: Vec<(WorkerId, Incarnation)>,
}

impl EpochDurable {
    /// Records that `worker` recovered in `incarnation`, keeping the latest.
    fn record(&mut self, worker: WorkerId, incarnation: Incarnation) {
        match self.recovered.binary_search_by_key(&worker, |&(w, _)| w) {
            Ok(i) => self.recovered[i].1 = self.recovered[i].1.max(incarnation),
            Err(i) => self.recovered.insert(i, (worker, incarnation)),
        }
    }

    /// Takes the epoch accepted under the larger ballot, the larger
    /// promise, and every recovery recorded.
    pub fn join(&mut self, other: &EpochDurable) {
        if other.accepted > self.accepted {
            self.accepted = other.accepted;
            self.epoch = other.epoch;
            self.adopted = other.adopted;
        }
        self.promised = self.promised.max(other.promised);
        for &(w, i) in &other.recovered {
            self.record(w, i);
        }
    }
}

/// One replica of an epoch counter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct EpochReplica {
    incarnation: Incarnation,
    durable: EpochDurable,
    recovering: bool,
}

impl EpochReplica {
    /// A replica that has never answered, on a worker at `incarnation`: it
    /// starts at the zero epoch.
    pub fn new(incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            ..Self::default()
        }
    }

    /// A replica restarted, at `incarnation`, with the state it stored.
    pub fn from_durable(durable: EpochDurable, incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable,
            recovering: false,
        }
    }

    /// A replica that lost its state, restarted at `incarnation`: it
    /// answers every request with [`EpochAnswer::Recovering`] until
    /// [`recover`](Self::recover).
    pub fn recovering(incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable: EpochDurable::default(),
            recovering: true,
        }
    }

    /// The state to store.
    pub fn durable(&self) -> &EpochDurable {
        &self.durable
    }

    /// The epoch accepted last.
    pub fn epoch(&self) -> Epoch {
        self.durable.epoch
    }

    /// The ballot the epoch was accepted under, the largest one accepted:
    /// it never goes back.
    pub fn accepted(&self) -> Epoch {
        self.durable.accepted
    }

    /// Whether the replica still waits to recover.
    pub fn is_recovering(&self) -> bool {
        self.recovering
    }

    /// Ends recovery with what a [`Recovery`] read from the other replicas,
    /// and answers again. Store the state before answering.
    pub fn recover(&mut self, found: &EpochDurable) {
        self.durable.join(found);
        // Whatever it holds now, this replica did not accept it.
        self.durable.adopted = self.durable.accepted != Epoch::ZERO;
        self.recovering = false;
    }

    /// Handles a request from worker `from` and returns the reply. If
    /// [`durable`](Self::durable) changed, store it before sending the
    /// reply.
    pub fn handle(&mut self, from: WorkerId, request: EpochRequest) -> EpochReply {
        let id = request.id();
        let answer = self.answer(from, request);
        EpochReply {
            id,
            incarnation: self.incarnation,
            recovered: self.durable.recovered.clone(),
            answer,
        }
    }

    fn answer(&mut self, from: WorkerId, request: EpochRequest) -> EpochAnswer {
        if self.recovering {
            return EpochAnswer::Recovering;
        }
        let d = &mut self.durable;
        match request {
            EpochRequest::Query { .. } => EpochAnswer::Query {
                epoch: d.epoch,
                accepted: d.accepted,
                adopted: d.adopted,
                promised: d.promised,
            },
            EpochRequest::Recover { id } => {
                d.record(from, id.incarnation);
                EpochAnswer::Query {
                    epoch: d.epoch,
                    accepted: d.accepted,
                    adopted: d.adopted,
                    promised: d.promised,
                }
            }
            EpochRequest::Prepare { ballot, .. } => {
                if ballot > d.promised {
                    d.promised = ballot;
                    EpochAnswer::Promise {
                        epoch: d.epoch,
                        accepted: d.accepted,
                        adopted: d.adopted,
                    }
                } else {
                    EpochAnswer::Rejected { above: d.promised }
                }
            }
            EpochRequest::Store { ballot, .. } if ballot < d.promised => {
                EpochAnswer::Rejected { above: d.promised }
            }
            // Accepting under a ballot promises it too.
            EpochRequest::Store { epoch, ballot, .. } => {
                d.promised = ballot;
                d.accepted = ballot;
                d.epoch = epoch;
                d.adopted = false;
                EpochAnswer::Stored
            }
        }
    }
}

/// Requests to send: (replica, request).
pub type Outgoing = Vec<(WorkerId, EpochRequest)>;

/// How an operation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EpochOutcome {
    /// A read returned this epoch.
    Read(Epoch),
    /// An increment made this epoch and stored it on a write quorum.
    Incremented(Epoch),
    /// A compare-and-set found the expected epoch and moved the counter to
    /// this one, which the caller made.
    Swapped(Epoch),
    /// A compare-and-set found this epoch instead of the expected one, and
    /// changed nothing.
    Mismatch(Epoch),
    /// A compare-and-set ran into other operations after storing its own
    /// epoch on some replicas: it may or may not take effect.
    Conflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Read,
    Increment,
    AdvanceIf(Epoch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Query,
    Prepare,
    Store,
    /// Waits for a higher-ranked maker's round, querying.
    Wait,
    Done,
}

/// The recoveries an operation has learned of, and the answers of the
/// current phase that still stand.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Answers {
    /// Per replica: the latest incarnation it recovered in.
    recovered: BTreeMap<WorkerId, Incarnation>,
    /// Per replica that answered the current phase: its incarnation, the
    /// ballot and epoch it reported accepting (zeros for a store), whether
    /// it adopted them in a recovery, and the ballot it promised (zero but
    /// for a query).
    current: BTreeMap<WorkerId, (Incarnation, Epoch, Epoch, bool, Epoch)>,
}

impl Answers {
    /// Takes in the recoveries a reply names, and drops the answers they
    /// make void. Returns whether the reply itself still stands.
    fn learn(&mut self, from: WorkerId, reply: &EpochReply) -> bool {
        for &(w, inc) in &reply.recovered {
            let known = self.recovered.entry(w).or_default();
            *known = (*known).max(inc);
        }
        let recovered = &self.recovered;
        self.current
            .retain(|w, (inc, ..)| recovered.get(w).is_none_or(|r| *inc >= *r));
        recovered.get(&from).is_none_or(|&r| reply.incarnation >= r)
    }

    /// The epoch accepted under the largest ballot among the answers that
    /// stand, with that ballot; how many answers stand; and how many of
    /// them report accepting that ballot themselves, not adopting it.
    fn found(&self) -> ((Epoch, Epoch), usize, usize) {
        let found = self
            .current
            .values()
            .map(|&(_, accepted, epoch, ..)| (accepted, epoch))
            .max()
            .unwrap_or_default();
        let with = self
            .current
            .values()
            .filter(|(_, accepted, _, adopted, _)| *accepted == found.0 && !adopted)
            .count();
        (found, self.current.len(), with)
    }

    /// The largest promise among the answers that stand.
    fn promised(&self) -> Epoch {
        self.current
            .values()
            .map(|&(.., promised)| promised)
            .max()
            .unwrap_or_default()
    }
}

/// One operation on an epoch counter, run by a client: a state machine that
/// takes replies and returns requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EpochOp {
    maker: (WorkerId, Incarnation),
    config: Config,
    id: RequestId,
    kind: Kind,
    phase: Phase,
    answers: Answers,
    /// The largest ballot, accepted or promised, any replica reported.
    above: Epoch,
    /// The ballot of the current round of Paxos.
    ballot: Epoch,
    /// The epochs an increment or compare-and-set stored as its own.
    mine: Vec<Epoch>,
    /// What the store phase stores, and under which ballot.
    store: (Epoch, Epoch),
    /// The order in which makers go.
    ranking: Ranking,
    /// The round of a higher-ranked maker it waits for.
    waiting: Option<Wait<Epoch>>,
    /// The rounds it started under ballots of its own.
    bids: u64,
    outcome: Option<EpochOutcome>,
}

impl EpochOp {
    fn start(
        maker: (WorkerId, Incarnation),
        config: Config,
        ranking: Ranking,
        op: u64,
        kind: Kind,
    ) -> (Self, Outgoing) {
        let mut this = Self {
            maker,
            config,
            id: RequestId {
                incarnation: maker.1,
                op,
                attempt: 0,
            },
            kind,
            phase: Phase::Query,
            answers: Answers::default(),
            above: Epoch::ZERO,
            ballot: Epoch::ZERO,
            mine: Vec::new(),
            store: (Epoch::ZERO, Epoch::ZERO),
            ranking,
            waiting: None,
            bids: 0,
            outcome: None,
        };
        let out = match kind {
            // The first ballot assumes the counter holds what is expected.
            Kind::AdvanceIf(expected) => {
                this.above = expected;
                this.prepare()
            }
            _ => this.resend(),
        };
        (this, out)
    }

    /// The operation's number and current attempt.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// How the operation ended, once it has.
    pub fn outcome(&self) -> Option<EpochOutcome> {
        self.outcome
    }

    /// Whether the operation is in a phase that queries: its query phase,
    /// or a wait for another maker's round. A query changes no replica, so
    /// a query sent in an earlier phase need not be delivered.
    pub fn is_querying(&self) -> bool {
        matches!(self.phase, Phase::Query | Phase::Wait)
    }

    /// Whether the operation waits for a higher-ranked maker's round.
    pub fn is_waiting(&self) -> bool {
        self.phase == Phase::Wait
    }

    /// How many rounds of Paxos the operation started under ballots of its
    /// own: the first after its query (none for a read that finds its
    /// epoch held), and one more each time another round passed it and it
    /// did not wait for that round, or waited for it in vain.
    pub fn bids(&self) -> u64 {
        self.bids
    }

    /// The epoch the current store phase stores, if the operation is in
    /// one: an increment's own, or one a read or compare-and-set writes
    /// back.
    pub fn storing(&self) -> Option<Epoch> {
        (self.phase == Phase::Store).then_some(self.store.0)
    }

    /// The requests of the current phase, for every replica that has not
    /// answered it yet. Messages may be lost; call it to send them again.
    pub fn resend(&self) -> Outgoing {
        let request = match self.phase {
            Phase::Done => return Vec::new(),
            Phase::Query | Phase::Wait => EpochRequest::Query { id: self.id },
            Phase::Prepare => EpochRequest::Prepare {
                id: self.id,
                ballot: self.ballot,
            },
            Phase::Store => EpochRequest::Store {
                id: self.id,
                epoch: self.store.0,
                ballot: self.store.1,
            },
        };
        self.config
            .replicas()
            .iter()
            .filter(|r| !self.answers.current.contains_key(r))
            .map(|&r| (r, request))
            .collect()
    }

    /// One round of the caller's loop has passed: messages may be lost, so
    /// the current phase goes again to the replicas that have not answered;
    /// an operation that waits for another maker's round polls again, and
    /// goes on after [`PATIENCE`](crate::register::PATIENCE) polls that
    /// found it unresolved.
    pub fn tick(&mut self) -> Outgoing {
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
            Next::Bid => self.again(),
        }
    }

    fn enter(&mut self, phase: Phase) -> Outgoing {
        self.phase = phase;
        self.answers.current.clear();
        self.resend()
    }

    /// This operation as a proposer of rounds.
    fn proposer(&self) -> Proposer {
        (self.maker.0, self.maker.1, 0)
    }

    /// Whether this operation yields to the round of `ballot`.
    fn yields_to(&self, ballot: &Epoch) -> bool {
        self.ranking
            .yields(self.proposer(), (ballot.maker, ballot.incarnation, 0))
    }

    /// A phase was rejected for `above`: wait for that round if its maker
    /// ranks above this one, else start over above it.
    fn rejected(&mut self, above: Epoch) -> Outgoing {
        self.above = self.above.max(above);
        if self.yields_to(&above) {
            self.waiting = Some(Wait::new(above));
            self.id.attempt += 1;
            return self.enter(Phase::Wait);
        }
        self.again()
    }

    /// A read quorum answered a poll while the operation waits for another
    /// maker's round.
    fn polled(&mut self) -> Outgoing {
        let Some(mut w) = self.waiting else {
            return self.again();
        };
        let ((accepted, _), _, _) = self.answers.found();
        let promised = self.answers.promised();
        match w.polled(accepted, promised, |b| self.yields_to(b)) {
            // The round stored its epoch, or a round of a maker that does
            // not go first passed it: start over above it.
            Next::Bid => self.again(),
            _ => {
                self.waiting = Some(w);
                Vec::new()
            }
        }
    }

    /// Starts over in a new attempt, as a round above everything seen: a
    /// read refused while it stores an epoch again goes on as a round that
    /// stores it under a ballot of its own.
    fn again(&mut self) -> Outgoing {
        self.waiting = None;
        self.id.attempt += 1;
        self.prepare()
    }

    /// Starts a round of Paxos with a ballot above everything seen.
    fn prepare(&mut self) -> Outgoing {
        self.ballot = self.above.next(self.maker.0, self.maker.1);
        self.bids += 1;
        self.waiting = None;
        self.enter(Phase::Prepare)
    }

    fn finish(&mut self, outcome: EpochOutcome) -> Outgoing {
        self.phase = Phase::Done;
        self.outcome = Some(outcome);
        Vec::new()
    }

    /// Handles a reply from replica `from`. Returns the requests to send
    /// next. Replies from other replicas, to other requests and to an
    /// earlier phase are ignored, and so are answers from replicas still
    /// recovering and from an incarnation older than a recovery the
    /// operation learned of.
    pub fn handle(&mut self, from: WorkerId, reply: EpochReply) -> Outgoing {
        if reply.id != self.id
            || self.phase == Phase::Done
            || self.config.replicas().binary_search(&from).is_err()
        {
            return Vec::new();
        }
        if !self.answers.learn(from, &reply) || reply.answer == EpochAnswer::Recovering {
            return Vec::new();
        }
        let quorum = self.config.quorum();
        let reported = match (self.phase, reply.answer) {
            (
                Phase::Query | Phase::Wait,
                EpochAnswer::Query {
                    epoch,
                    accepted,
                    adopted,
                    promised,
                },
            ) => {
                self.above = self.above.max(promised);
                (accepted, epoch, adopted, promised)
            }
            (
                Phase::Prepare,
                EpochAnswer::Promise {
                    epoch,
                    accepted,
                    adopted,
                },
            ) => (accepted, epoch, adopted, Epoch::ZERO),
            (Phase::Store, EpochAnswer::Stored) => Default::default(),
            // One rejection ends the phase: the replica will not change its
            // mind, and the others may be down for good. The operation
            // waits for the round that passed it, or starts over above it.
            (Phase::Prepare | Phase::Store, EpochAnswer::Rejected { above }) => {
                return self.rejected(above);
            }
            _ => return Vec::new(),
        };
        self.above = self.above.max(reported.0);
        self.answers.current.insert(
            from,
            (
                reply.incarnation,
                reported.0,
                reported.1,
                reported.2,
                reported.3,
            ),
        );
        let ((accepted, found), answered, with_found) = self.answers.found();
        match self.phase {
            Phase::Wait if answered >= quorum.read() => self.polled(),
            Phase::Query if answered >= quorum.read() => match self.kind {
                // A new value needs a round of its own: a store under a
                // ballot that no read quorum promised could pass a round
                // that a smaller ballot is running.
                Kind::Increment => self.prepare(),
                _ if with_found >= quorum.write() => self.finish(EpochOutcome::Read(found)),
                // Accept the epoch again under the ballot it was accepted
                // under: the same value under the same ballot.
                _ => {
                    self.store = (found, accepted);
                    self.enter(Phase::Store)
                }
            },
            Phase::Prepare if answered >= quorum.read() => {
                self.decide(found, with_found >= quorum.write())
            }
            Phase::Store if answered >= quorum.write() => {
                let (epoch, _) = self.store;
                let outcome = match self.kind {
                    Kind::Read => EpochOutcome::Read(epoch),
                    Kind::Increment => EpochOutcome::Incremented(epoch),
                    Kind::AdvanceIf(_) if self.mine.contains(&epoch) => {
                        EpochOutcome::Swapped(epoch)
                    }
                    Kind::AdvanceIf(_) => EpochOutcome::Mismatch(epoch),
                };
                self.finish(outcome)
            }
            _ => Vec::new(),
        }
    }

    /// Decides what a round stores under its ballot, once a read quorum
    /// promised it, from the epoch accepted under the largest ballot among
    /// the promises, `found`, and whether a write quorum reported that
    /// ballot.
    fn decide(&mut self, found: Epoch, chosen: bool) -> Outgoing {
        if self.mine.contains(&found) {
            // An epoch of its own, stored in an earlier round, is the
            // value: it took.
            if chosen {
                let outcome = match self.kind {
                    Kind::Increment => EpochOutcome::Incremented(found),
                    _ => EpochOutcome::Swapped(found),
                };
                return self.finish(outcome);
            }
            self.store = (found, self.ballot);
            return self.enter(Phase::Store);
        }
        let expected = match self.kind {
            Kind::AdvanceIf(expected) => expected,
            // An increment moves the counter from whatever it holds: the
            // ballot is above every epoch the promises reported.
            Kind::Increment => found,
            Kind::Read if chosen => return self.finish(EpochOutcome::Read(found)),
            Kind::Read => {
                self.store = (found, self.ballot);
                return self.enter(Phase::Store);
            }
        };
        if found == expected {
            self.mine.push(self.ballot);
            self.store = (self.ballot, self.ballot);
            return self.enter(Phase::Store);
        }
        if !self.mine.is_empty() {
            // Another epoch came after one of its stores, which may still
            // surface: whether it took effect is unknown.
            return self.finish(EpochOutcome::Conflict);
        }
        if chosen {
            return self.finish(EpochOutcome::Mismatch(found));
        }
        // Store the epoch found under the ballot first, so that the
        // mismatch reported stays true.
        self.store = (found, self.ballot);
        self.enter(Phase::Store)
    }
}

/// A worker's handle on one epoch counter: its replica set, and the
/// numbering of its operations.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EpochClient {
    id: WorkerId,
    incarnation: Incarnation,
    config: Config,
    next_op: u64,
    ranking: Vec<WorkerId>,
}

impl EpochClient {
    /// A client on worker `id`, at its `incarnation`, for the counter kept
    /// by `config`. The incarnation must be new at each start of the
    /// worker's process. The worker must run one increment or
    /// compare-and-set of the counter at a time; reads may run alongside.
    pub fn new(id: WorkerId, incarnation: Incarnation, config: Config) -> Self {
        Self {
            id,
            incarnation,
            config,
            next_op: 0,
            ranking: Vec::new(),
        }
    }

    /// Ranks the makers of this counter's rounds, highest first: an
    /// operation rejected for the ballot of a maker ranked above it waits
    /// for that round rather than bidding again. Makers left out rank below
    /// every one listed; ties go by worker id and incarnation.
    pub fn with_ranking(mut self, ranking: Vec<WorkerId>) -> Self {
        self.ranking = ranking;
        self
    }

    /// Numbers this client's next operation `op`, for a worker that keeps
    /// one numbering across its operations of every kind: operation numbers
    /// must differ within an incarnation.
    pub fn numbered_from(mut self, op: u64) -> Self {
        self.next_op = op.saturating_sub(1);
        self
    }

    /// The replica set.
    pub fn config(&self) -> &Config {
        &self.config
    }

    fn op(&mut self, kind: Kind) -> (EpochOp, Outgoing) {
        self.next_op += 1;
        EpochOp::start(
            (self.id, self.incarnation),
            self.config.clone(),
            Ranking::new(self.ranking.clone()),
            self.next_op,
            kind,
        )
    }

    /// Starts a read.
    pub fn read(&mut self) -> (EpochOp, Outgoing) {
        self.op(Kind::Read)
    }

    /// Starts an increment.
    pub fn increment(&mut self) -> (EpochOp, Outgoing) {
        self.op(Kind::Increment)
    }

    /// Starts a compare-and-set: moves the counter to a new epoch made by
    /// this worker if it holds `expected` ([`Epoch::ZERO`] for a counter
    /// never incremented).
    pub fn advance_if(&mut self, expected: Epoch) -> (EpochOp, Outgoing) {
        self.op(Kind::AdvanceIf(expected))
    }

    /// Starts the recovery of this worker's replica, which lost its state.
    pub fn recover(&mut self) -> (Recovery, Outgoing) {
        self.next_op += 1;
        Recovery::start(self.id, self.incarnation, self.config.clone(), self.next_op)
    }
}

/// The reading that a replica that lost its state takes before it answers
/// again: the epochs, promises and recorded recoveries of enough other
/// replicas that every read and write quorum includes one of them. That is
/// `n + 1 − min(r, w)` of the others, which with majority quorums is a
/// majority of the whole set.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Recovery {
    me: WorkerId,
    config: Config,
    id: RequestId,
    need: usize,
    answered: BTreeMap<WorkerId, Incarnation>,
    found: EpochDurable,
}

impl Recovery {
    /// Starts the recovery of the replica on worker `me`, restarted at
    /// `incarnation`, of the counter kept by `config`. `op` must differ
    /// from the numbers of the worker's operations in that incarnation.
    pub fn start(
        me: WorkerId,
        incarnation: Incarnation,
        config: Config,
        op: u64,
    ) -> (Self, Outgoing) {
        let q = config.quorum();
        let need = q.n() + 1 - q.read().min(q.write());
        let this = Self {
            me,
            config,
            id: RequestId {
                incarnation,
                op,
                attempt: 0,
            },
            need,
            answered: BTreeMap::new(),
            found: EpochDurable::default(),
        };
        let out = this.resend();
        (this, out)
    }

    /// How many other replicas must answer.
    pub fn need(&self) -> usize {
        self.need
    }

    /// The queries for the other replicas that have not answered.
    pub fn resend(&self) -> Outgoing {
        if self.done().is_some() {
            return Vec::new();
        }
        self.config
            .replicas()
            .iter()
            .filter(|&&r| r != self.me && !self.answered.contains_key(&r))
            .map(|&r| (r, EpochRequest::Recover { id: self.id }))
            .collect()
    }

    /// Takes a reply from replica `from`. Replies from replicas that are
    /// recovering too do not count.
    pub fn handle(&mut self, from: WorkerId, reply: EpochReply) {
        if from == self.me
            || reply.id != self.id
            || self.config.replicas().binary_search(&from).is_err()
            || self.answered.contains_key(&from)
        {
            return;
        }
        if let EpochAnswer::Query {
            epoch,
            accepted,
            adopted,
            promised,
        } = reply.answer
        {
            self.answered.insert(from, reply.incarnation);
            self.found.join(&EpochDurable {
                epoch,
                accepted,
                adopted,
                promised,
                recovered: reply.recovered,
            });
        }
    }

    /// What the replica recovers, once enough replicas answered.
    pub fn done(&self) -> Option<&EpochDurable> {
        (self.answered.len() >= self.need).then_some(&self.found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replicas 1, 2, 3 at incarnation 1, and whether each is up.
    type Replicas = Vec<(WorkerId, EpochReplica, bool)>;

    fn replicas(up: &[bool]) -> Replicas {
        up.iter()
            .enumerate()
            .map(|(i, &up)| (i as WorkerId + 1, EpochReplica::new(1), up))
            .collect()
    }

    /// Delivers every request at once to the live replicas and every reply
    /// back, until the operation is done or stuck.
    fn run(op: &mut EpochOp, mut out: Outgoing, rs: &mut Replicas) -> Option<EpochOutcome> {
        while !out.is_empty() {
            let mut next = Vec::new();
            for (to, req) in out {
                if let Some((_, r, true)) = rs.iter_mut().find(|(id, _, _)| *id == to) {
                    let reply = r.handle(99, req);
                    next.extend(op.handle(to, reply));
                }
            }
            out = next;
        }
        op.outcome()
    }

    fn config() -> Config {
        Config::majority([1, 2, 3]).unwrap()
    }

    fn store(r: &mut EpochReplica, epoch: Epoch) {
        r.handle(
            99,
            EpochRequest::Store {
                id: RequestId::default(),
                epoch,
                ballot: epoch,
            },
        );
    }

    #[test]
    fn increments_count_up_and_reads_see_them() {
        let mut rs = replicas(&[true, true, false]);
        let mut a = EpochClient::new(10, 1, config());
        let mut b = EpochClient::new(20, 4, config());
        let (mut op, out) = a.increment();
        let Some(EpochOutcome::Incremented(e1)) = run(&mut op, out, &mut rs) else {
            panic!()
        };
        assert_eq!(
            e1,
            Epoch {
                number: 1,
                maker: 10,
                incarnation: 1
            }
        );
        let (mut op, out) = b.increment();
        let Some(EpochOutcome::Incremented(e2)) = run(&mut op, out, &mut rs) else {
            panic!()
        };
        assert_eq!((e2.number, e2.maker, e2.incarnation), (2, 20, 4));
        let (mut op, out) = a.read();
        assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e2)));
    }

    #[test]
    fn no_quorum_no_increment() {
        let mut rs = replicas(&[true, false, false]);
        let (mut op, out) = EpochClient::new(10, 1, config()).increment();
        assert_eq!(run(&mut op, out, &mut rs), None);
        let (mut op, out) = EpochClient::new(10, 1, config()).read();
        assert_eq!(run(&mut op, out, &mut rs), None);
    }

    #[test]
    fn a_read_writes_back_an_epoch_a_minority_holds() {
        let mut rs = replicas(&[true, true, true]);
        let e = Epoch::ZERO.next(10, 1);
        store(&mut rs[0].1, e);
        let (mut op, out) = EpochClient::new(20, 1, config()).read();
        assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e)));
        assert!(rs.iter().filter(|(_, r, _)| r.epoch() == e).count() >= 2);
    }

    #[test]
    fn advance_if_swaps_only_from_the_expected_epoch() {
        let mut rs = replicas(&[true, true, false]);
        let mut a = EpochClient::new(10, 1, config());
        let mut b = EpochClient::new(20, 1, config());
        let (mut op, out) = a.advance_if(Epoch::ZERO);
        let Some(EpochOutcome::Swapped(e1)) = run(&mut op, out, &mut rs) else {
            panic!()
        };
        assert_eq!(e1.number, 1);
        // Two from the same epoch: the first swaps, the second finds it.
        let (mut first, out1) = a.advance_if(e1);
        let (mut second, out2) = b.advance_if(e1);
        let Some(EpochOutcome::Swapped(e2)) = run(&mut first, out1, &mut rs) else {
            panic!()
        };
        assert!(e2 > e1);
        assert_eq!(
            run(&mut second, out2, &mut rs),
            Some(EpochOutcome::Mismatch(e2))
        );
        let (mut op, out) = b.read();
        assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e2)));
    }

    #[test]
    fn a_mismatch_writes_back_the_epoch_it_found() {
        let mut rs = replicas(&[true, true, true]);
        let e = Epoch::ZERO.next(30, 1);
        store(&mut rs[2].1, e);
        // Replica 3 alone holds `e`; the compare-and-set's quorum is
        // replicas 2 and 3, and it stores `e` again under its ballot before
        // reporting it.
        rs[0].2 = false;
        let (mut op, out) = EpochClient::new(10, 1, config()).advance_if(Epoch::ZERO);
        assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Mismatch(e)));
        assert!(rs.iter().filter(|(_, r, _)| r.epoch() == e).count() >= 2);
    }

    #[test]
    fn a_promise_refuses_older_stores() {
        let mut r = EpochReplica::new(1);
        let low = Epoch::ZERO.next(10, 1);
        let ballot = Epoch {
            number: 5,
            maker: 20,
            incarnation: 1,
        };
        let id = RequestId::default();
        let answer = |r: &mut EpochReplica, req| r.handle(99, req).answer;
        assert!(matches!(
            answer(&mut r, EpochRequest::Prepare { id, ballot }),
            EpochAnswer::Promise { .. }
        ));
        let older = EpochRequest::Store {
            id,
            epoch: low,
            ballot: low,
        };
        assert_eq!(
            answer(&mut r, older),
            EpochAnswer::Rejected { above: ballot }
        );
        // The promised proposer writes back what it found, under its ballot.
        let back = EpochRequest::Store {
            id,
            epoch: low,
            ballot,
        };
        assert_eq!(answer(&mut r, back), EpochAnswer::Stored);
        assert_eq!(r.epoch(), low);
        assert_eq!(r.accepted(), ballot);
    }

    #[test]
    fn a_replica_that_lost_its_state_recovers_before_answering() {
        let mut rs = replicas(&[true, true, false]);
        let mut a = EpochClient::new(10, 1, config());
        let (mut op, out) = a.increment();
        let Some(EpochOutcome::Incremented(e)) = run(&mut op, out, &mut rs) else {
            panic!()
        };
        // Replica 1 loses its state and restarts at incarnation 2.
        rs[0].1 = EpochReplica::recovering(2);
        rs[2].2 = true;
        let id = RequestId::default();
        assert_eq!(
            rs[0].1.handle(99, EpochRequest::Query { id }).answer,
            EpochAnswer::Recovering
        );
        // A read from replicas 1 and 3 alone cannot complete.
        rs[1].2 = false;
        let (mut op, out) = a.read();
        assert_eq!(run(&mut op, out, &mut rs), None);
        // Replica 1 needs 2 of the others: with replica 2 back, it
        // recovers.
        rs[1].2 = true;
        let (mut rec, out) = EpochClient::new(1, 2, config()).recover();
        assert_eq!(rec.need(), 2);
        for (to, req) in out {
            let reply = rs[to as usize - 1].1.handle(1, req);
            rec.handle(to, reply);
        }
        let found = rec.done().expect("recovered").clone();
        rs[0].1.recover(&found);
        assert_eq!(rs[0].1.epoch(), e);
        rs[1].2 = false;
        let (mut op, out) = a.read();
        assert_eq!(run(&mut op, out, &mut rs), Some(EpochOutcome::Read(e)));
    }

    /// Delivers the requests of `out` addressed to the replicas in `to`,
    /// from worker `from`, and returns what the operation sends next.
    fn send(
        op: &mut EpochOp,
        rs: &mut Replicas,
        from: WorkerId,
        out: &Outgoing,
        to: &[WorkerId],
    ) -> Outgoing {
        let mut next = Vec::new();
        for &(r, req) in out.iter().filter(|(r, _)| to.contains(r)) {
            let reply = rs[r as usize - 1].1.handle(from, req);
            next.extend(op.handle(r, reply));
        }
        next
    }

    /// An epoch a replica adopted when it recovered does not count as held
    /// by that replica. Before it lost its state, the replica promised a
    /// round that it had accepted nothing; the round goes on and swaps. Had
    /// a read counted the adopted epoch, it would have returned an epoch
    /// that was never the value.
    #[test]
    fn an_adopted_epoch_does_not_count_as_held() {
        let mut rs = replicas(&[true, true, true]);
        // Worker 20's swap from zero stores (1, 20) on replica 2 only.
        let (mut lost, out) = EpochClient::new(20, 1, config()).advance_if(Epoch::ZERO);
        let stores = send(&mut lost, &mut rs, 20, &out, &[1, 2]);
        send(&mut lost, &mut rs, 20, &stores, &[2]);
        let theirs = rs[1].1.epoch();
        // Worker 30's swap from zero is promised by replicas 1 and 3, which
        // have accepted nothing.
        let (mut swap, out) = EpochClient::new(30, 1, config()).advance_if(Epoch::ZERO);
        let stores = send(&mut swap, &mut rs, 30, &out, &[1, 3]);
        // Replica 3 loses its state and recovers from replicas 1 and 2: it
        // adopts (1, 20) and the promise to worker 30.
        rs[2].1 = EpochReplica::recovering(2);
        let (mut rec, out) = EpochClient::new(3, 2, config()).recover();
        for (to, req) in out {
            let reply = rs[to as usize - 1].1.handle(3, req);
            rec.handle(to, reply);
        }
        rs[2].1.recover(&rec.done().unwrap().clone());
        assert_eq!(rs[2].1.epoch(), theirs);
        // A read from replicas 2 and 3 sees (1, 20) twice, once adopted: it
        // is not held by a write quorum, and the read goes on.
        let (mut read, out) = EpochClient::new(10, 1, config()).read();
        let next = send(&mut read, &mut rs, 10, &out, &[2, 3]);
        assert_eq!(read.outcome(), None);
        // The swap completes on replicas 1 and 3.
        send(&mut swap, &mut rs, 30, &stores, &[1, 3]);
        let Some(EpochOutcome::Swapped(swapped)) = swap.outcome() else {
            panic!("{:?}", swap.outcome())
        };
        assert!(theirs < swapped);
        let read = run(&mut read, next, &mut rs);
        assert_eq!(read, Some(EpochOutcome::Read(swapped)));
    }

    /// The value is the epoch accepted under the largest ballot, not the
    /// largest epoch: an epoch of its own that a round finds on a replica,
    /// under a smaller ballot than another epoch, did not take.
    #[test]
    fn a_passed_round_does_not_swap() {
        let mut rs = replicas(&[true, true, true]);
        let a = Epoch::ZERO.next(5, 1);
        for (_, r, _) in rs.iter_mut() {
            store(r, a);
        }
        // Worker 20 ranks first.
        let mut p = EpochClient::new(20, 1, config()).with_ranking(vec![20, 10]);
        let mut q = EpochClient::new(10, 1, config()).with_ranking(vec![20, 10]);
        // Worker 20 prepares (2, 20) on replicas 1 and 3, and stores its
        // epoch on replica 1 only.
        let (mut slow, out) = p.advance_if(a);
        let p_stores = send(&mut slow, &mut rs, 20, &out, &[1, 3]);
        send(&mut slow, &mut rs, 20, &p_stores, &[1]);
        // Worker 10 is refused by replica 3, and waits for worker 20's
        // round, which replicas 2 and 3 show unresolved for as many polls
        // as it waits. It then prepares (3, 10) on replicas 2 and 3, finds
        // `a`, and stores its epoch on replica 2 only.
        let (mut fast, out) = q.advance_if(a);
        let mut out = send(&mut fast, &mut rs, 10, &out, &[3]);
        assert!(fast.is_waiting());
        while fast.is_waiting() {
            send(&mut fast, &mut rs, 10, &out, &[2, 3]);
            out = fast.tick();
        }
        assert_eq!(fast.bids(), 2);
        let q_stores = send(&mut fast, &mut rs, 10, &out, &[2, 3]);
        let theirs = rs[1].1.epoch();
        send(&mut fast, &mut rs, 10, &q_stores, &[2]);
        assert_eq!(
            rs[1].1.epoch(),
            Epoch::ZERO.next(5, 1).next(10, 1).next(10, 1)
        );
        // Worker 20's store is refused by replica 3; it prepares (4, 20) on
        // replicas 1 and 3, finds its own epoch and stores it again: the
        // swap takes.
        let out = send(&mut slow, &mut rs, 20, &p_stores, &[3]);
        let out = send(&mut slow, &mut rs, 20, &out, &[1, 3]);
        send(&mut slow, &mut rs, 20, &out, &[1, 3]);
        let Some(EpochOutcome::Swapped(swapped)) = slow.outcome() else {
            panic!("{:?}", slow.outcome())
        };
        // Replica 2 holds worker 10's epoch, larger than the value but
        // under a smaller ballot. Worker 10's next round must find the
        // value, and not swap from `a` too.
        assert_ne!(theirs, swapped);
        assert!(rs[1].1.epoch() > swapped);
        let out = send(&mut fast, &mut rs, 10, &q_stores, &[3]);
        let outcome = run(&mut fast, out, &mut rs);
        assert_eq!(outcome, Some(EpochOutcome::Conflict));
        let (mut op, out) = q.read();
        assert_eq!(
            run(&mut op, out, &mut rs),
            Some(EpochOutcome::Read(swapped))
        );
    }

    /// An increment stored on replica 1, which then loses its state, and on
    /// replica 2 only after replica 2 answered replica 1's recovery: the
    /// increment must not count replica 1's lost answer.
    #[test]
    fn an_answer_lost_in_a_recovery_does_not_count() {
        let mut rs = replicas(&[true, true, true]);
        let mut a = EpochClient::new(10, 1, config());
        let (mut op, out) = a.increment();
        // The query and the prepare reach replicas 1 and 2.
        let mut out = out;
        let mut stores = Vec::new();
        for _ in 0..2 {
            stores.clear();
            for (to, req) in out.into_iter().filter(|(to, _)| *to != 3) {
                let reply = rs[to as usize - 1].1.handle(10, req);
                stores.extend(op.handle(to, reply));
            }
            out = stores.clone();
        }
        assert!(
            stores
                .iter()
                .all(|(_, r)| matches!(r, EpochRequest::Store { .. }))
        );
        // The store reaches replica 1, which answers and loses its state.
        let (_, s1) = stores.iter().find(|(to, _)| *to == 1).unwrap();
        let ack1 = rs[0].1.handle(10, *s1);
        assert!(op.handle(1, ack1).is_empty());
        rs[0].1 = EpochReplica::recovering(2);
        // Replica 1 recovers from replicas 2 and 3, before they hold it.
        let (mut rec, out) = EpochClient::new(1, 2, config()).recover();
        for (to, req) in out {
            let reply = rs[to as usize - 1].1.handle(1, req);
            rec.handle(to, reply);
        }
        let found = rec.done().unwrap().clone();
        rs[0].1.recover(&found);
        assert_eq!(rs[0].1.epoch(), Epoch::ZERO);
        // Now the store reaches replica 2: its answer names the recovery,
        // which voids replica 1's.
        let (_, s2) = stores.iter().find(|(to, _)| *to == 2).unwrap();
        let ack2 = rs[1].1.handle(10, *s2);
        assert_eq!(ack2.recovered, vec![(1, 2)]);
        assert!(op.handle(2, ack2).is_empty());
        assert_eq!(op.outcome(), None, "replica 1's lost answer must not count");
        let resend = op.resend();
        assert!(resend.iter().any(|(to, _)| *to == 1));
        let Some(EpochOutcome::Incremented(e)) = run(&mut op, resend, &mut rs) else {
            panic!()
        };
        // Any read now sees it.
        rs[1].2 = false;
        let (mut read, out) = a.read();
        assert_eq!(run(&mut read, out, &mut rs), Some(EpochOutcome::Read(e)));
    }
}
