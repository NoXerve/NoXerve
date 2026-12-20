//! Recovering a replica that lost its state, from a quorum of the others.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::operation::Outgoing;
use super::replica::EpochDurable;
use super::{EpochAnswer, EpochReply, EpochRequest};
use crate::Incarnation;
use crate::register::{Config, RequestId};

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
            claim: _,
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
