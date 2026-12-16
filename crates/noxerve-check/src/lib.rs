//! Protocol checks for NoXerve's runtime primitives. Both run the real
//! state machines of `noxerve-replication`, not a second description of
//! them:
//!
//! - [`lease_model`]: a Stateright model of the lease. It explores every
//!   interleaving of a small configuration (three voters, two candidates, a
//!   few ticks of true time) over a network that loses, duplicates and
//!   reorders messages, with drifting clocks and crashes, and checks safety
//!   and liveness properties.
//! - [`bus`]: a seeded simulation bus. One seed drives lease voters and
//!   candidates and register replicas and clients through long runs with
//!   loss, duplication, delay, partitions, crashes, skewed clocks and
//!   process pauses, then heals the faults and requires progress. The same
//!   seed always gives the same event log.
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
pub mod register_model;

use noxerve_placement::WorkerId;
use noxerve_replication::lease::{Instant, LeaseReply, LeaseRequest, LeaseVoter, Refusal};

/// A bug planted in the checks' adapters, to show that the checks find it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mutant {
    /// No planted bug: the protocol as it is.
    #[default]
    None,
    /// A voter refuses a renewal under a token it never voted for (it
    /// missed the grant), and the holder stops at once on any refused
    /// renewal. The lease is then lost with nothing failed.
    MissedGrant,
}

/// Hands `request` from candidate `from` to `voter` at `now`, with the
/// planted bug `mutant`, and returns the reply.
pub fn answer(
    mutant: Mutant,
    voter: &mut LeaseVoter,
    from: WorkerId,
    request: LeaseRequest,
    now: Instant,
) -> LeaseReply {
    let LeaseRequest::Renew { round, token, .. } = request else {
        return voter.handle(from, request, now);
    };
    if mutant == Mutant::None {
        return voter.handle(from, request, now);
    }
    let durable = voter.durable();
    let reply = if durable.holder == Some(from) && durable.highest == token {
        voter.handle(from, request, now)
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
