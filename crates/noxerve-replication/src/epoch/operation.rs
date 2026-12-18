//! One operation on an epoch counter, from its first request to its
//! outcome, and the client that numbers operations.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::recovery::Recovery;
use super::{Epoch, EpochAnswer, EpochReply, EpochRequest};
use crate::Incarnation;
use crate::contention::{Next, Proposer, Ranking, Wait};
use crate::register::{Config, RequestId};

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
