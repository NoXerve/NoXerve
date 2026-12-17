//! Protocol checks for NoXerve's runtime primitives. Both run the real
//! state machines of `noxerve-replication`, not a second description of
//! them:
//!
//! - [`hold_model`]: a Stateright model of the hold. It explores every
//!   interleaving of a small configuration (three voters, two candidates, a
//!   few rounds) over a network that loses, duplicates and reorders
//!   messages, with stalled rounds, crashes and wrong membership verdicts,
//!   and checks safety and liveness properties.
//! - [`bus`]: a seeded simulation bus. One seed drives hold voters and
//!   candidates and register replicas and clients through long runs with
//!   loss, duplication, delay, partitions, crashes, process pauses, members
//!   that run their rounds at any pace, and wrong membership verdicts, then
//!   heals the faults and requires progress. The same seed always gives the
//!   same event log.
//!
//! - [`calls`]: a seeded simulation bus of calls with effect keys, over
//!   the real register, effect records and draws by pedigree. Copies of
//!   one call run side by side, arrive after it ended, and outlive crashes;
//!   an effect key still runs once while its record is kept, and a retried
//!   call draws the same workers for the same attempt.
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
pub mod calls;
pub mod epoch_model;
pub mod hold_model;
pub mod linearizable;
pub mod register_model;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{HoldReply, HoldRequest, HoldVoter, Refusal};

/// A bug planted in the checks' adapters, to show that the checks find it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mutant {
    /// No planted bug: the protocol as it is.
    #[default]
    None,
    /// A voter refuses a confirm under a token it never granted (it missed
    /// the grant), and the holder stops at once on any refused confirm. The
    /// hold is then lost with nothing failed.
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
    voter: &mut HoldVoter,
    from: WorkerId,
    request: &HoldRequest,
) -> HoldReply {
    match (mutant, request) {
        (Mutant::None, _) => voter.handle(from, request),
        (Mutant::AnswerBeforeStore, HoldRequest::Grant { .. }) => voter.vote(from, request).reply,
        (Mutant::MissedGrant, &HoldRequest::Confirm { round, token, .. }) => {
            let durable = voter.durable();
            let of_record =
                durable.highest == token && durable.holder.is_some_and(|h| h.worker == from);
            let reply = if of_record {
                voter.handle(from, request)
            } else {
                HoldReply::Refused {
                    round,
                    refusal: Refusal::Superseded,
                    highest: durable.highest,
                }
            };
            // A refusal the holder stops at at once, whatever the reason: a
            // version newer than any the holder can have.
            match reply {
                HoldReply::Refused { round, highest, .. } => HoldReply::Refused {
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
