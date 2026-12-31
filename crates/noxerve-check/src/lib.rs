//! Protocol checks for NoXerve's runtime primitives. Both run the real
//! state machines of `noxerve-replication`, not a second description of
//! them:
//!
//! - [`hold_model`]: a Stateright model of the hold. It explores every
//!   schedule that a budget of faults makes of a small configuration (three
//!   voters, two candidates, a few rounds), over a network that hands
//!   messages over in the order they were sent ([`flight`]) and loses,
//!   duplicates and reorders them as faults, with stalled rounds, crashes
//!   and wrong membership verdicts, and checks safety and liveness
//!   properties.
//! - [`votes_model`]: a Stateright model of how one attempt for a hold ends:
//!   by its votes, or because too few voters can be reached. Messages take
//!   any number of rounds, and no round count bounds a run.
//! - [`waits_model`]: a Stateright model of candidates that wait for a
//!   hold while some reach only some voters: once the holder is gone, one
//!   that reaches a quorum gets the hold, within a bound in messages.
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
//! - [`reconcile_model`]: a Stateright model of reconciliation. It explores
//!   every order in which whole copies compare, and workers that join take
//!   the content from several sources, while links close, sources crash and
//!   the joining worker's program writes.
//!
//! - [`stem_model`], [`decree_model`] and [`outcome_model`]: Stateright
//!   models of the stem set. The first covers a change agreed by its
//!   keepers; the second, the decree of an object across changes, as
//!   Vertical Paxos under the current rules; the third, the earlier designs
//!   that reviews found unsound, each with the execution that broke it.
//!   The stem set is not built yet, so these models state its rules
//!   themselves.
//!
//! - [`joint_model`]: a Stateright model of joint actions across keyed
//!   objects, over the joint-action machine of each object's holder: legs,
//!   pledges and refusals by rank, answers saved before they leave, retries
//!   on `joint-ended`, handovers and the outbox, over a network that loses,
//!   duplicates and reorders frames.
//!
//! [`linearizable`] checks the register and epoch counter histories the bus
//! and the models record.
//!
//! Voters sign their answers, and holders carry certificates, as in the
//! runtime, under [`MODEL`]: a signature scheme as unforgeable within the
//! checks as Ed25519, and cheaper. An equivocating voter ([`lie`]) signs
//! whatever it is asked to.

#![forbid(unsafe_code)]

pub mod bus;
pub mod calls;
pub mod decree_model;
pub mod epoch_model;
pub mod flight;
pub mod hold_model;
pub mod joint_model;
pub mod linearizable;
pub mod move_model;
pub mod outcome_model;
pub mod reconcile_model;
pub mod register_model;
pub mod stem_model;
pub mod votes_model;
pub mod waits_model;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    HoldReply, HoldRequest, HoldVoter, Holder, Refusal, Scheme, Signature, SignatureScheme, Signer,
    VoterKey, next_token,
};

/// The checks' signature scheme: a key names its worker in its first 8
/// bytes, and a signature is a keyed BLAKE3 hash of the message under the
/// key. Nothing in the checks signs for a key but its owner.
pub struct ModelScheme;

impl SignatureScheme for ModelScheme {
    fn name(&self) -> &'static str {
        "model"
    }

    fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
        *signature == model_signature(key, message)
    }

    fn owner(&self, key: &VoterKey) -> WorkerId {
        owner(key)
    }
}

/// A scheme that takes every signature: a sink built on it checks nothing,
/// which [`Mutant::TrustingFence`] plants.
pub struct TrustingScheme;

impl SignatureScheme for TrustingScheme {
    fn name(&self) -> &'static str {
        "trusting"
    }

    fn verify(&self, _: &VoterKey, _: &[u8], _: &Signature) -> bool {
        true
    }

    fn owner(&self, key: &VoterKey) -> WorkerId {
        owner(key)
    }
}

static MODEL_SCHEME: ModelScheme = ModelScheme;
static TRUSTING_SCHEME: TrustingScheme = TrustingScheme;

/// The checks' signature scheme.
pub const MODEL: Scheme = Scheme::new(&MODEL_SCHEME);

/// The scheme of [`Mutant::TrustingFence`].
pub const TRUSTING: Scheme = Scheme::new(&TRUSTING_SCHEME);

pub(crate) fn owner(key: &VoterKey) -> WorkerId {
    let mut first = [0u8; 8];
    first.copy_from_slice(&key[..8]);
    u64::from_be_bytes(first)
}

fn model_signature(key: &VoterKey, message: &[u8]) -> Signature {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(message);
    let mut out = [0u8; 64];
    h.finalize_xof().fill(&mut out);
    out
}

/// The key of worker `id` under [`MODEL`], which signs for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModelKey(pub WorkerId);

impl ModelKey {
    /// The public key.
    pub fn public(self) -> VoterKey {
        let mut k = [0x5a; 32];
        k[..8].copy_from_slice(&self.0.to_be_bytes());
        k
    }
}

impl Signer for ModelKey {
    fn key(&self) -> VoterKey {
        self.public()
    }

    fn sign(&self, message: &[u8]) -> Signature {
        model_signature(&self.public(), message)
    }
}

/// The answer of an equivocating voter to `request` from candidate `from`
/// in its lifetime `incarnation`: it grants every grant and confirm, would
/// grant every pre-vote, and takes every release and handover, keeping
/// nothing. A voter that keeps its rules never votes for two holders in one
/// epoch; this one does whenever it is asked to.
pub fn lie(from: WorkerId, incarnation: u64, request: &HoldRequest) -> HoldReply {
    let asker = Holder {
        worker: from,
        incarnation,
    };
    match *request {
        HoldRequest::PreVote { round, .. } => HoldReply::PreVote {
            round,
            refusal: None,
            highest: Stamp::default(),
        },
        HoldRequest::Grant { round, token, .. } | HoldRequest::Confirm { round, token, .. } => {
            HoldReply::Granted {
                round,
                token,
                holder: asker,
            }
        }
        HoldRequest::Release {
            round,
            token,
            successor: Some(successor),
            ..
        } => HoldReply::Granted {
            round,
            token: next_token(token),
            holder: successor,
        },
        HoldRequest::Release { round, .. } => HoldReply::Released { round },
    }
}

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
    /// The sink's fence takes every signature as valid: an epoch nobody
    /// granted, under a forged certificate, fences out the holder.
    TrustingFence,
    /// The sink is a plain fence on tokens, which checks no certificate: it
    /// takes effects of two holders of one epoch, and an epoch nobody
    /// granted.
    PlainSink,
    /// A handover carries no state version: the voters vote it, and the
    /// successor takes it, whatever the versions they know. A successor
    /// behind the state is then stopped at its first confirm.
    BlindHandover,
    /// A voter that lost its state votes again, from nothing: it grants an
    /// epoch it granted before it lost its state, to another candidate.
    AmnesicVoter,
    /// A voter that promised a move of its set still grants and confirms
    /// on it.
    FrozenVoter,
    /// An install that leaves a new voter's epochs where they were,
    /// instead of raising them to the move's floor.
    MoveWithoutFloor,
    /// Candidates that do not drop replies from a voter's lifetime that a
    /// recovery ended.
    UnfencedRecovery,
    /// Voters that sign their votes without their incarnation: every vote
    /// names the first, so a voter that lost its state and votes again in
    /// an epoch whose vote it forgot signs what reads as a proof that it
    /// lied.
    UnsignedIncarnation,
    /// A voter that lost its state and has not recovered says that it can
    /// vote, so a move freezes the old set for a new one that cannot.
    UnreadyMove,
    /// A voter that recovers does not see the moves that the voters it
    /// reads sealed, and takes itself for one that the new set never had.
    UnreadSeal,
    /// A voter that catches up takes a set that a move made for a first
    /// one: it votes there from nothing.
    NamedAsFirst,
    /// A voter that recovers keeps only the newest tenure that may be held,
    /// as a list capped at one for each installed voter it read does when it
    /// read one: a newer epoch that a quorum never granted ends an older one
    /// that is held.
    CappedTenures,
    /// A voter that could not vote yet drops the requests it kept once it
    /// can, instead of deciding them: it answers them never.
    DropsKept,
    /// A voter that cannot come to vote with the workers in reach refuses
    /// a release as `recovering` and keeps nothing of it: once it can vote,
    /// it answers it never.
    ForgetsRefused,
    /// A candidate that starts again uses the set that the voters name, and
    /// knows no moves to it.
    ForgottenMoves,
    /// An install keeps a tenure that may be held only if it is the only
    /// one.
    OneCarried,
    /// A voter that recovered takes the epochs it read for released.
    RecoveredAsFree,
    /// A candidate gives an attempt up after a count of its own rounds,
    /// whether or not the voters are still about to answer.
    Deadline,
    /// A candidate does not hear from its links that there is no way to a
    /// voter, nor that a link closed.
    DeafToLinks,
}

/// Hands `request` from candidate `from`, which came on its link `link`, to
/// `voter`, with the planted bug `mutant`, and returns the reply. The voter
/// stores what it decides at once, as a voter whose storage never fails.
/// `proven` says that the request carries a valid certificate
/// ([`HoldRequest::proves`]).
pub fn answer(
    mutant: Mutant,
    voter: &mut HoldVoter,
    from: WorkerId,
    link: u64,
    request: &HoldRequest,
    proven: bool,
) -> HoldReply {
    let handle = |voter: &mut HoldVoter, request: &HoldRequest| {
        voter.handle_on(from, link, request, proven, |_| true)
    };
    match (mutant, request) {
        (Mutant::None | Mutant::Deadline | Mutant::DeafToLinks, _) => handle(voter, request),
        (
            Mutant::BlindHandover,
            &HoldRequest::Release {
                round,
                token,
                successor,
                waits,
                ..
            },
        ) => handle(
            voter,
            &HoldRequest::Release {
                round,
                token,
                successor,
                // The voter's own: it passes, and tells the voter nothing.
                version: voter.durable().version,
                waits,
            },
        ),
        (Mutant::AnswerBeforeStore, HoldRequest::Grant { .. }) => {
            voter.vote(from, request, proven).reply
        }
        (Mutant::MissedGrant, HoldRequest::Confirm { round, token, .. }) => {
            let (round, token) = (*round, *token);
            let durable = voter.durable();
            let of_record =
                durable.highest == token && durable.holder.is_some_and(|h| h.worker == from);
            let reply = if of_record {
                handle(voter, request)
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
        _ => handle(voter, request),
    }
}
