//! One operation on an epoch counter, from its first request to its
//! outcome, and the client that numbers operations.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::recovery::Recovery;
use super::{Claim, Epoch, EpochAnswer, EpochReply, EpochRequest};
use crate::Incarnation;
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
    /// Waits for an operation that goes first, querying.
    Wait,
    Done,
}

/// What a replica that answered the current phase reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Report {
    /// The replica's incarnation.
    incarnation: Incarnation,
    /// The ballot and epoch it accepted last (zeros for a store), and
    /// whether it adopted them in a recovery.
    accepted: Epoch,
    epoch: Epoch,
    adopted: bool,
    /// The ballot it promised, and the claim under it (for a query).
    promised: Epoch,
    claim: Option<Claim>,
}

/// The recoveries an operation has learned of, and the answers of the
/// current phase that still stand.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Answers {
    /// Per replica: the latest incarnation it recovered in.
    recovered: BTreeMap<WorkerId, Incarnation>,
    /// Per replica that answered the current phase: what it reported.
    current: BTreeMap<WorkerId, Report>,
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
            .retain(|w, a| recovered.get(w).is_none_or(|r| a.incarnation >= *r));
        recovered.get(&from).is_none_or(|&r| reply.incarnation >= r)
    }

    /// The epoch accepted under the largest ballot among the answers that
    /// stand, with that ballot; how many answers stand; and how many of
    /// them report accepting that ballot themselves, not adopting it.
    fn found(&self) -> ((Epoch, Epoch), usize, usize) {
        let found = self
            .current
            .values()
            .map(|a| (a.accepted, a.epoch))
            .max()
            .unwrap_or_default();
        let with = self
            .current
            .values()
            .filter(|a| a.accepted == found.0 && !a.adopted)
            .count();
        (found, self.current.len(), with)
    }

    /// How many answers report the ballot of `claim`, or a larger one,
    /// accepted.
    fn stored(&self, claim: &Claim) -> usize {
        self.current
            .values()
            .filter(|a| !a.adopted && a.accepted >= claim.ballot)
            .count()
    }
}

/// One operation on an epoch counter, run by a client: a state machine that
/// takes replies and returns requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EpochOp {
    /// What its epochs and ballots have in common: all but the number.
    names: Epoch,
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
    /// The largest number the operation had seen when it began to contend:
    /// the smaller, the longer it has run.
    since: u64,
    /// The rounds it started under ballots of its own.
    bids: u64,
    /// The claim it waits for, and whether a read quorum answered the
    /// current poll.
    waiting: Option<(Claim, bool)>,
    /// How many polls showed a claim that goes first, by its ballot.
    polls: BTreeMap<Epoch, u64>,
    outcome: Option<EpochOutcome>,
}

impl EpochOp {
    fn start(
        maker: (WorkerId, Incarnation),
        config: Config,
        op: u64,
        kind: Kind,
    ) -> (Self, Outgoing) {
        let mut this = Self {
            names: Epoch {
                number: 0,
                maker: maker.0,
                incarnation: maker.1,
                op,
            },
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
            since: 0,
            bids: 0,
            waiting: None,
            polls: BTreeMap::new(),
            outcome: None,
        };
        let out = match kind {
            // The first ballot assumes the counter holds what is expected.
            Kind::AdvanceIf(expected) => {
                this.above = expected;
                this.since = expected.number;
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
    /// or a wait for an operation that goes first. A query changes no
    /// replica, so a query sent in an earlier phase need not be delivered.
    pub fn is_querying(&self) -> bool {
        matches!(self.phase, Phase::Query | Phase::Wait)
    }

    /// Whether the operation waits for one that goes first.
    pub fn is_waiting(&self) -> bool {
        self.phase == Phase::Wait
    }

    /// How many rounds of Paxos the operation started under ballots of its
    /// own: the first after its query (none for a read that finds its
    /// epoch held), and one more each time another round passed it.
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
                since: self.since,
                bids: self.bids,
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
    /// the current phase goes again to the replicas that have not answered.
    /// An operation that waits for one that goes first polls the replicas
    /// again, or turns to the next claim, or to its own round, once
    /// [`Claim::patience`] polls showed the one it waited for.
    pub fn tick(&mut self) -> Outgoing {
        let Some((claim, true)) = self.waiting else {
            return self.resend();
        };
        *self.polls.entry(claim.ballot).or_default() += 1;
        if self.gave_up(&claim) {
            // The same answers may name another claim that goes before it.
            return self.contend();
        }
        self.wait(claim)
    }

    fn enter(&mut self, phase: Phase) -> Outgoing {
        self.phase = phase;
        self.answers.current.clear();
        self.resend()
    }

    /// This operation's claim, under its current ballot.
    fn claim(&self) -> Claim {
        Claim {
            ballot: Epoch {
                number: self.ballot.number,
                ..self.names
            },
            since: self.since,
            bids: self.bids,
        }
    }

    /// Whether the operation waits for `claim`: it is no false one, goes
    /// first, and has not been polled for as often as the operation waits.
    fn yields_to(&self, claim: &Claim) -> bool {
        claim.is_possible() && claim.precedes(&self.claim()) && !self.gave_up(claim)
    }

    /// Whether the operation has polled for `claim` as often as it waits.
    fn gave_up(&self, claim: &Claim) -> bool {
        let polls = self.polls.get(&claim.ballot).copied().unwrap_or(0);
        polls >= claim.patience()
    }

    /// Waits for `claim`, with a new poll.
    fn wait(&mut self, claim: Claim) -> Outgoing {
        self.waiting = Some((claim, false));
        self.id.attempt += 1;
        self.enter(Phase::Wait)
    }

    /// A replica rejected the current phase: it promised `above`, and keeps
    /// `claim`. Wait if the claim goes first, else start over above it.
    fn rejected(&mut self, above: Epoch, claim: Option<Claim>) -> Outgoing {
        self.above = self.above.max(above);
        // The first ballot of a compare-and-set came from the epoch it
        // expects, which may be old: it contends since now.
        let first = self.phase == Phase::Prepare && self.bids == 1;
        if first && matches!(self.kind, Kind::AdvanceIf(_)) {
            self.since = self.above.number;
        }
        match claim.filter(|c| self.yields_to(c)) {
            Some(claim) => self.wait(claim),
            None => self.again(),
        }
    }

    /// A read quorum answered a query: wait for the claim that goes first,
    /// if one goes before this operation, else start a round. The claim it
    /// waits for counts also when no replica that answered names it any
    /// more: another round passed it, and its operation claims again. A
    /// claim is done once a write quorum accepted its ballot or a larger
    /// one.
    fn contend(&mut self) -> Outgoing {
        let write = self.config.quorum().write();
        let answers = &self.answers.current;
        let first = answers
            .values()
            .filter_map(|a| a.claim)
            .chain(self.waiting.map(|(claim, _)| claim))
            .filter(|c| self.yields_to(c) && self.answers.stored(c) < write)
            .min_by_key(Claim::order);
        let Some(claim) = first else {
            return self.again();
        };
        self.waiting = Some((claim, true));
        self.phase = Phase::Wait;
        Vec::new()
    }

    /// Starts over in a new attempt, as a round above everything seen: a
    /// read refused while it stores an epoch again goes on as a round that
    /// stores it under a ballot of its own.
    fn again(&mut self) -> Outgoing {
        self.waiting = None;
        self.id.attempt += 1;
        self.prepare()
    }

    /// Starts a round of Paxos with a ballot above everything seen: the
    /// `k`-th round by `k²`, so that an operation whose messages are slow
    /// still gets above the rounds that start meanwhile.
    fn prepare(&mut self) -> Outgoing {
        self.bids += 1;
        let leap = self.bids.saturating_mul(self.bids);
        self.ballot = Epoch {
            number: self.above.number.saturating_add(leap),
            ..self.names
        };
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
                    claim,
                },
            ) => {
                self.above = self.above.max(promised);
                Report {
                    incarnation: reply.incarnation,
                    accepted,
                    epoch,
                    adopted,
                    promised,
                    claim,
                }
            }
            (
                Phase::Prepare,
                EpochAnswer::Promise {
                    epoch,
                    accepted,
                    adopted,
                },
            ) => Report {
                incarnation: reply.incarnation,
                accepted,
                epoch,
                adopted,
                ..Report::default()
            },
            (Phase::Store, EpochAnswer::Stored) => Report {
                incarnation: reply.incarnation,
                ..Report::default()
            },
            // One rejection ends the phase: the replica will not change its
            // mind, and the others may be down for good. The operation
            // waits for the one that goes first, or starts over above it.
            (Phase::Prepare | Phase::Store, EpochAnswer::Rejected { above, claim }) => {
                return self.rejected(above, claim);
            }
            _ => return Vec::new(),
        };
        self.above = self.above.max(reported.accepted);
        self.answers.current.insert(from, reported);
        let ((accepted, found), answered, with_found) = self.answers.found();
        match self.phase {
            Phase::Wait if answered >= quorum.read() => self.contend(),
            Phase::Query if answered >= quorum.read() => match self.kind {
                // A new value needs a round of its own: a store under a
                // ballot that no read quorum promised could pass a round
                // that a smaller ballot is running.
                Kind::Increment => {
                    self.since = self.above.number;
                    self.contend()
                }
                _ if with_found >= quorum.write() => self.finish(EpochOutcome::Read(found)),
                // Accept the epoch again under the ballot it was accepted
                // under: the same value under the same ballot.
                _ => {
                    self.since = self.above.number;
                    self.store = (found, accepted);
                    self.enter(Phase::Store)
                }
            },
            Phase::Prepare if answered >= quorum.read() => {
                self.decide(found, with_found >= quorum.write())
            }
            Phase::Store if answered >= quorum.write() => {
                let outcome = self.reports(self.store.0);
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
        let took = self.mine.contains(&found);
        let expected = match self.kind {
            Kind::AdvanceIf(expected) => Some(expected),
            // An increment moves the counter from whatever it holds: the
            // ballot is above every epoch the promises reported.
            Kind::Increment => Some(found),
            Kind::Read => None,
        };
        if !took && expected == Some(found) {
            self.mine.push(self.ballot);
            self.store = (self.ballot, self.ballot);
            return self.enter(Phase::Store);
        }
        // The round changes nothing: store the epoch found under the ballot
        // first, so that what the operation reports stays true.
        self.store = (found, self.ballot);
        let out = self.enter(Phase::Store);
        let outcome = match self.kind {
            // Another epoch came after one of its stores, which may still
            // surface: whether it took effect is unknown.
            Kind::AdvanceIf(_) if !took && !self.mine.is_empty() => EpochOutcome::Conflict,
            // A write quorum holds the epoch already.
            _ if chosen => self.reports(found),
            _ => return out,
        };
        self.finish(outcome);
        // Nobody waits for the answers. An operation that contended still
        // sends the store: others wait for its round until it stores.
        if self.bids > 1 { out } else { Vec::new() }
    }

    /// What the operation reports once a write quorum holds `epoch`.
    fn reports(&self, epoch: Epoch) -> EpochOutcome {
        match self.kind {
            Kind::Read => EpochOutcome::Read(epoch),
            Kind::Increment => EpochOutcome::Incremented(epoch),
            // An epoch of its own, stored in an earlier round, is the
            // value: it took.
            Kind::AdvanceIf(_) if self.mine.contains(&epoch) => EpochOutcome::Swapped(epoch),
            Kind::AdvanceIf(_) => EpochOutcome::Mismatch(epoch),
        }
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
}

impl EpochClient {
    /// A client on worker `id`, at its `incarnation`, for the counter kept
    /// by `config`. The incarnation must be new at each start of the
    /// worker's process. Any number of its operations may run at once.
    pub fn new(id: WorkerId, incarnation: Incarnation, config: Config) -> Self {
        Self {
            id,
            incarnation,
            config,
            next_op: 0,
        }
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
