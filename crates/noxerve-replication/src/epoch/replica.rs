//! One replica of an epoch counter: what it stores before it answers, and
//! how it answers.

use noxerve_placement::WorkerId;

use super::{Claim, Epoch, EpochAnswer, EpochReply, EpochRequest};
use crate::Incarnation;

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
    /// The claim under the ballot it promised last, if that round makes
    /// one. Not stored: it orders rounds, and what the replica accepts does
    /// not depend on it.
    claim: Option<Claim>,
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

    /// Records that `worker` lost its state and started again at
    /// `incarnation`. Store the state before the next reply.
    pub fn record(&mut self, worker: WorkerId, incarnation: Incarnation) {
        self.durable.record(worker, incarnation);
    }

    /// Forgets the recoveries of the workers that `keep` refuses, those of
    /// no set that this replica may answer for.
    pub fn limit_recoveries(&mut self, keep: impl Fn(WorkerId) -> bool) {
        self.durable.recovered.retain(|(w, _)| keep(*w));
    }

    /// A replica restarted, at `incarnation`, with the state it stored.
    pub fn from_durable(durable: EpochDurable, incarnation: Incarnation) -> Self {
        Self {
            incarnation,
            durable,
            recovering: false,
            claim: None,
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
            claim: None,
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

    /// Ends recovery with what a [`Recovery`](super::Recovery) read from the other replicas,
    /// and answers again. Store the state before answering.
    pub fn recover(&mut self, found: &EpochDurable) {
        self.durable.join(found);
        // Whatever it holds now, this replica did not accept it.
        self.durable.adopted = self.durable.accepted != Epoch::ZERO;
        self.recovering = false;
    }

    /// The claim under the ballot it promised last, if that round makes
    /// one. It stands when this replica accepts the ballot: the round is
    /// done when a write quorum has, which one replica cannot tell.
    pub fn claim(&self) -> Option<Claim> {
        self.claim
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
        match request {
            EpochRequest::Query { .. } => self.report(),
            EpochRequest::Recover { id } => {
                self.durable.record(from, id.incarnation);
                self.report()
            }
            EpochRequest::Prepare {
                ballot,
                since,
                bids,
                ..
            } => {
                // A ballot names its operation: an equal one is the same
                // round, which asks again, and its promise stands.
                if ballot < self.durable.promised {
                    return self.rejected();
                }
                let d = &mut self.durable;
                d.promised = ballot;
                self.claim = (bids > 1).then_some(Claim {
                    ballot,
                    since,
                    bids,
                });
                EpochAnswer::Promise {
                    epoch: d.epoch,
                    accepted: d.accepted,
                    adopted: d.adopted,
                }
            }
            EpochRequest::Store { ballot, .. } if ballot < self.durable.promised => self.rejected(),
            // Accepting under a ballot promises it too, and a larger one
            // passes the round promised last.
            EpochRequest::Store { epoch, ballot, .. } => {
                self.claim = self.claim.filter(|c| c.ballot == ballot);
                let d = &mut self.durable;
                d.promised = ballot;
                d.accepted = ballot;
                d.epoch = epoch;
                d.adopted = false;
                EpochAnswer::Stored
            }
        }
    }

    fn rejected(&self) -> EpochAnswer {
        EpochAnswer::Rejected {
            above: self.durable.promised,
            claim: self.claim,
        }
    }

    /// The answer to a query.
    fn report(&self) -> EpochAnswer {
        let d = &self.durable;
        EpochAnswer::Query {
            epoch: d.epoch,
            accepted: d.accepted,
            adopted: d.adopted,
            promised: d.promised,
            claim: self.claim,
        }
    }
}
