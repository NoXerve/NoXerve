//! Protocol checks for NoXerve's runtime primitives. Both run the real
//! state machines of `noxerve-replication`, not a second description of
//! them:
//!
//! - [`lease_model`]: a Stateright model of the lease. It explores every
//!   interleaving of a small configuration (three voters, two candidates, a
//!   few rounds) over a network that loses, duplicates and reorders
//!   messages, with stalled rounds, crashes and wrong membership verdicts,
//!   and checks safety and liveness properties.
//! - [`bus`]: a seeded simulation bus. One seed drives lease voters and
//!   candidates and register replicas and clients through long runs with
//!   loss, duplication, delay, partitions, crashes, process pauses, members
//!   that run their rounds at any pace, and wrong membership verdicts, then
//!   heals the faults and requires progress. The same seed always gives the
//!   same event log.
//!
//! - [`epoch_model`]: a Stateright model of the epoch counter. It explores
//!   every interleaving of three replicas and two clients over a network
//!   that loses, duplicates and reorders messages, with restarts that keep
//!   or lose a replica's state, and checks the counter's laws.
//!
//! [`linearizable`] checks the register and epoch counter histories the bus
//! and the models record.

#![forbid(unsafe_code)]

pub mod bus;
pub mod epoch_model;
pub mod lease_model;
pub mod linearizable;

use noxerve_placement::WorkerId;
use noxerve_replication::lease::{LeaseReply, LeaseRequest, LeaseVoter, Refusal};

/// A bug planted in the checks' adapters, to show that the checks find it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mutant {
    /// No planted bug: the protocol as it is.
    #[default]
    None,
    /// A voter refuses a confirm under a token it never granted (it missed
    /// the grant), and the holder stops at once on any refused confirm. The
    /// lease is then lost with nothing failed.
    MissedGrant,
    /// A voter answers a grant before it stores it, and the write is lost:
    /// the voter grants the same epoch again.
    AnswerBeforeStore,
}

/// Hands `request` from candidate `from` to `voter`, with the planted bug
/// `mutant`, and returns the reply. The voter stores what it decides at
/// once, as a voter whose storage never fails.
pub fn answer(
    mutant: Mutant,
    voter: &mut LeaseVoter,
    from: WorkerId,
    request: &LeaseRequest,
) -> LeaseReply {
    match (mutant, request) {
        (Mutant::None, _) => voter.handle(from, request),
        (Mutant::AnswerBeforeStore, LeaseRequest::Grant { .. }) => voter.vote(from, request).reply,
        (Mutant::MissedGrant, &LeaseRequest::Confirm { round, token, .. }) => {
            let durable = voter.durable();
            let of_record =
                durable.highest == token && durable.holder.is_some_and(|h| h.worker == from);
            let reply = if of_record {
                voter.handle(from, request)
            } else {
                LeaseReply::Refused {
                    round,
                    refusal: Refusal::Superseded,
                    highest: durable.highest,
                }
            };
            // A refusal the holder stops at at once, whatever the reason: a
            // version newer than any the holder can have.
            match reply {
                LeaseReply::Refused { round, highest, .. } => LeaseReply::Refused {
                    round,
                    refusal: Refusal::Behind { version: u64::MAX },
                    highest,
                },
                reply => reply,
            }
        }
        _ => voter.handle(from, request),
    }
}
