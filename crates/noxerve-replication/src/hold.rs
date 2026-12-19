//! State kind `hold`: a hold fenced by epoch, held by a majority of a
//! fixed set of voters. No clock decides anything.
//!
//! Three state machines take part. A [`HoldVoter`] runs on each voter and
//! decides whom it grants the hold to. A [`HoldCandidate`] runs on every
//! member that may have the hold; it asks for the hold, confirms it while
//! it holds it, and releases or hands it over. A [`SinkFence`] runs wherever
//! the holder's effects land.
//!
//! # Authority is the epoch
//!
//! A grant names a new **epoch**, carried as the [`Stamp`] `(epoch, 0)`.
//! A voter grants only a token newer than every token it has granted, and
//! stores it before it answers, so the voters keep an epoch counter: every
//! epoch is granted by a majority to at most one candidate, and a candidate
//! that asks after a tenure began asks for a newer epoch. The holder sends
//! its token with every effect, and a sink refuses an effect older than the
//! newest it has taken. So:
//!
//! - epochs are unique and grow from tenure to tenure;
//! - each epoch has at most one holder;
//! - each fenced sink takes effects in epoch order and never takes an older
//!   epoch after a newer one.
//!
//! These hold under any pace, pause and loss. Nothing here claims that two
//! members never act at the same instant: a holder that pauses may act once
//! more after a newer holder began, and only a fence stops that effect.
//!
//! # Holding
//!
//! A voter that granted the hold to a holder grants it to nobody else while
//! the holder keeps it: until the holder releases it or hands it over, or
//! the voter's membership declares the holder's lifetime dead ([`Verdict`],
//! [`HoldVoter::lifetime`]). Only then can a candidate win a newer epoch,
//! and the holder learns it is behind and stops:
//!
//! - a confirm round ([`HoldCandidate::confirm`]) that a majority cannot
//!   answer with the holder's own epoch;
//! - a newer epoch from elsewhere ([`HoldCandidate::observe`]): the new
//!   holder's announcement, or a sink's refusal;
//! - a suspicion of its own lifetime ([`HoldCandidate::suspected`]); it
//!   holds again only under a new grant.
//!
//! A holder also stops after [`HoldConfig::stop_after`] of its own rounds
//! without a successful confirm. That rule is local and serves liveness
//! only: a holder cut off from the voters stops acting on its own.
//!
//! # Signed answers and certificates
//!
//! Every answer of a voter is signed with its peer key ([`SignedReply`]),
//! and a candidate counts only answers that verify under the key of the
//! voter that sent them. A grant is a signed **vote** for one holder in one
//! epoch; the votes of a quorum form the holder's [`Certificate`], which it
//! sends with its epoch, so that a sink outside the group can check that the
//! epoch was granted ([`Fence`]). Two votes of one key for two holders in
//! one epoch are a [`Proof`] that the key's owner lied; a candidate stops
//! counting the answers of a key once it holds a proof against it
//! ([`HoldCandidate::evict`]).
//!
//! # Handing over
//!
//! A holder hands the hold to a named successor by a release that names
//! it: each voter that takes it grants the next epoch to the successor at
//! once, and signs a vote for it. With the votes of a quorum, the former
//! holder sends the successor its certificate, and the successor holds the
//! next epoch from then on, with no attempt of its own. Nobody holds an
//! epoch between the two, and the former holder stopped acting before it
//! asked.
//!
//! # Rounds, not time
//!
//! A candidate's only notion of time is its own **round**: the caller calls
//! [`HoldCandidate::tick`] at whatever pace it likes, and every wait is a
//! count of ticks: the rank's wait before an attempt, the wait after a
//! failed one, resends, and the holder's confirm rounds. Voters have no
//! timers at all. Rounds pace one member's own loop; no message carries
//! them, and no member compares them with another's.
//!
//! # Durable state
//!
//! A voter's [`VoterDurable`] must survive restarts. [`HoldVoter::vote`]
//! decides without changing the voter, and returns the state to store with
//! the reply; the caller stores it, then hands it to
//! [`HoldVoter::stored`], and only then sends the reply. A voter whose
//! write fails keeps its old state and sends nothing. A voter that restarts
//! with its stored state goes on at once: it promised nothing for a time. A
//! voter without durable state answers every request with
//! [`Refusal::Recovering`] ([`recovering`]).

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::{GroupSalt, View, WorkerId, place};

use crate::{Error, Incarnation, Stamp};

mod moving;
mod recovery;
mod signed;
mod tenures;

pub use moving::*;
pub use recovery::*;
pub use signed::*;
pub use tenures::*;

/// Names one round of a candidate's requests, so replies can be matched.
/// The incarnation keeps the rounds of a restarted candidate apart from
/// those of its earlier lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoundId {
    /// The candidate's incarnation.
    pub incarnation: Incarnation,
    /// Counts the candidate's rounds within the incarnation.
    pub seq: u64,
}

/// The voters of one hold, and the counts of rounds a candidate waits.
/// Every count is in the candidate's own rounds ([`HoldCandidate::tick`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HoldConfig {
    voters: Vec<WorkerId>,
    instance: Instance,
    scheme: Scheme,
    faults: Faults,
    step: u64,
    retry: u64,
    resend: u64,
    attempt: u64,
    confirm_every: u64,
    stop_after: u64,
}

impl HoldConfig {
    /// A hold over `voters`. Defaults: a rank waits 2 rounds per place
    /// before an attempt, a failed attempt 4 more; unanswered requests go
    /// out again every 2 rounds; an attempt or a release that no majority
    /// answers is given up after 10; the holder confirms every 5 rounds and
    /// stops after 20 without a successful confirm.
    pub fn new(voters: impl IntoIterator<Item = WorkerId>) -> Result<Self, Error> {
        let voters: BTreeSet<_> = voters.into_iter().collect();
        if voters.is_empty() {
            return Err(Error::NoVoters);
        }
        Ok(Self {
            voters: voters.into_iter().collect(),
            instance: Instance::default(),
            scheme: Scheme::ED25519,
            faults: Faults::Crash,
            step: 2,
            retry: 4,
            resend: 2,
            attempt: 10,
            confirm_every: 5,
            stop_after: 20,
        })
    }

    /// Names the hold instance that every signed statement is about.
    pub fn with_instance(mut self, instance: Instance) -> Self {
        self.instance = instance;
        self
    }

    /// Sets how signatures are checked: [`Scheme::ED25519`] by default.
    pub fn with_scheme(mut self, scheme: Scheme) -> Self {
        self.scheme = scheme;
        self
    }

    /// Sets the rounds a candidate waits per place of its rank before an
    /// attempt.
    pub fn with_step(mut self, step: u64) -> Self {
        self.step = step;
        self
    }

    /// Sets the rounds a candidate waits after a failed attempt (the rank's
    /// wait comes on top).
    pub fn with_retry(mut self, retry: u64) -> Self {
        self.retry = retry;
        self
    }

    /// Sets the rounds after which unanswered requests are sent again.
    pub fn with_resend(mut self, resend: u64) -> Self {
        self.resend = resend.max(1);
        self
    }

    /// Sets the rounds after which an attempt or a release that no majority
    /// answered is given up.
    pub fn with_attempt(mut self, attempt: u64) -> Self {
        self.attempt = attempt.max(1);
        self
    }

    /// Sets how often the holder confirms its epoch, and after how many
    /// rounds without a successful confirm it stops. `stop_after = 0`: the
    /// holder never stops on its own; `confirm_every = 0` as well: it
    /// confirms only when asked.
    pub fn with_confirm(mut self, confirm_every: u64, stop_after: u64) -> Result<Self, Error> {
        if stop_after > 0 && (confirm_every == 0 || confirm_every >= stop_after) {
            return Err(Error::HoldRounds {
                confirm_every,
                stop_after,
            });
        }
        self.confirm_every = confirm_every;
        self.stop_after = stop_after;
        Ok(self)
    }

    /// The voters, sorted.
    pub fn voters(&self) -> &[WorkerId] {
        &self.voters
    }

    /// The hold instance.
    pub fn instance(&self) -> &Instance {
        &self.instance
    }

    /// How signatures are checked.
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The voters' fault model.
    pub fn faults(&self) -> Faults {
        self.faults
    }

    /// Votes needed: a quorum of the voters, under crash-tolerant
    /// majorities a majority.
    pub fn quorum(&self) -> usize {
        self.faults.quorum(self.voters.len())
    }

    /// Rounds per place of rank before an attempt.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// Rounds after a failed attempt.
    pub fn retry(&self) -> u64 {
        self.retry
    }

    /// Rounds between resends.
    pub fn resend(&self) -> u64 {
        self.resend
    }

    /// Rounds before an unanswered attempt or release is given up.
    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    /// Rounds between the holder's confirm rounds; 0 for none.
    pub fn confirm_every(&self) -> u64 {
        self.confirm_every
    }

    /// Rounds without a successful confirm after which the holder stops; 0
    /// for never.
    pub fn stop_after(&self) -> u64 {
        self.stop_after
    }
}

/// The ranking of `view`'s members as holders of the hold `name`, best
/// first: a member's rank is its position. Every member computes the same
/// order.
pub fn succession(salt: &GroupSalt, view: &View, name: &[u8]) -> Vec<WorkerId> {
    place(salt, view, b"noxerve hold", name, view.members().len())
}

/// The first token newer than `highest`: the next epoch. Stored voter state
/// of any earlier form, `(e, s)`, is followed by `(e + 1, 0)`.
pub fn next_token(highest: Stamp) -> Stamp {
    Stamp {
        epoch: highest.epoch.saturating_add(1),
        sequence: 0,
    }
}

/// A request from a candidate to a voter. Provisional: the wire format is
/// defined by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HoldRequest {
    /// "Would you grant me the hold now?" Changes nothing on the voter.
    PreVote {
        /// Matches the reply.
        round: RoundId,
        /// The candidate's state version.
        version: u64,
    },
    /// "Grant me the hold under this token."
    Grant {
        /// Matches the reply.
        round: RoundId,
        /// The new epoch.
        token: Stamp,
        /// The candidate's state version.
        version: u64,
    },
    /// "Is my token still your newest, and mine?" Sent by the holder.
    Confirm {
        /// Matches the reply.
        round: RoundId,
        /// The holder's token.
        token: Stamp,
        /// The holder's state version.
        version: u64,
        /// The certificate of the token, for a voter that asked to see it
        /// ([`Refusal::Unproven`]).
        certificate: Option<Certificate>,
    },
    /// "I have stopped; drop my hold", and with a successor, "grant the
    /// next epoch to that lifetime".
    Release {
        /// Matches the reply.
        round: RoundId,
        /// The token released.
        token: Stamp,
        /// The lifetime the hold is handed to, if any.
        successor: Option<Holder>,
        /// The holder's state version: a voter that knows a newer one
        /// votes no handover under it.
        version: u64,
    },
}

impl HoldRequest {
    /// The round the request belongs to.
    pub fn round(&self) -> RoundId {
        match self {
            Self::PreVote { round, .. }
            | Self::Grant { round, .. }
            | Self::Confirm { round, .. }
            | Self::Release { round, .. } => *round,
        }
    }
}

/// Why a voter said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// The voter has no durable state it can vouch for.
    Recovering,
    /// The candidate's state version is behind the voter's.
    Behind {
        /// The voter's version.
        version: u64,
    },
    /// Another member has the hold, and its lifetime is not over.
    Held {
        /// That holder.
        holder: WorkerId,
    },
    /// The token is not newer than the newest the voter has granted.
    Stale,
    /// The token of a confirm or release is no longer the voter's newest,
    /// or belongs to another member.
    Superseded,
    /// The voter promised a move of its voter set: it grants, confirms and
    /// releases nothing for this set any more ([`MoveDurable`]).
    Moving,
    /// The voter did not grant the token, and cannot tell whether a quorum
    /// did: the holder shows its certificate ([`OpenTenure`]).
    Unproven,
}

/// A voter's reply. Provisional: the wire format is defined by the protocol
/// specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HoldReply {
    /// The answer to a pre-vote.
    PreVote {
        /// Matches the request.
        round: RoundId,
        /// Why the voter would not grant now; `None` if it would.
        refusal: Option<Refusal>,
        /// The newest token the voter has granted.
        highest: Stamp,
    },
    /// A vote: the token is the voter's newest, granted to `holder`. The
    /// answer to a grant or a confirm, for the candidate; to a handover,
    /// for the successor.
    Granted {
        /// Matches the request.
        round: RoundId,
        /// The token.
        token: Stamp,
        /// The lifetime it is granted to.
        holder: Holder,
    },
    /// Yes to a confirm, from a voter that saw the certificate and has no
    /// vote to give for the token ([`OpenTenure`]): it counts for the
    /// confirm, and is no vote.
    Confirmed {
        /// Matches the request.
        round: RoundId,
        /// The token.
        token: Stamp,
        /// The lifetime that holds it.
        holder: Holder,
    },
    /// The release was applied, or had already been.
    Released {
        /// Matches the request.
        round: RoundId,
    },
    /// The grant, confirm or release was refused.
    Refused {
        /// Matches the request.
        round: RoundId,
        /// Why.
        refusal: Refusal,
        /// The newest token the voter has granted.
        highest: Stamp,
    },
}

impl HoldReply {
    /// The round the reply answers.
    pub fn round(&self) -> RoundId {
        match self {
            Self::PreVote { round, .. }
            | Self::Granted { round, .. }
            | Self::Confirmed { round, .. }
            | Self::Released { round }
            | Self::Refused { round, .. } => *round,
        }
    }
}

/// The answer of a voter without durable state: `recovering`, whatever the
/// request.
pub fn recovering(request: &HoldRequest) -> HoldReply {
    match *request {
        HoldRequest::PreVote { round, .. } => HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Recovering),
            highest: Stamp::default(),
        },
        _ => HoldReply::Refused {
            round: request.round(),
            refusal: Refusal::Recovering,
            highest: Stamp::default(),
        },
    }
}

/// A message between candidates.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PeerMessage {
    /// From a candidate to a member that a voter named as holder: "I am
    /// back, at this rank and state version, in this lifetime". A holder
    /// hands the hold over to the sender if the sender claims it, ranks
    /// earlier and is not behind; a member that does not hold the hold
    /// releases whatever token a voter may still keep for it, up to
    /// `token`.
    Back {
        /// The sender's rank.
        rank: u32,
        /// The sender's state version.
        version: u64,
        /// The sender's incarnation.
        incarnation: Incarnation,
        /// The newest epoch that a voter which named the receiver as holder
        /// keeps for it.
        token: Stamp,
        /// The sender wants the hold until it has it ([`Wish::Hold`]): a
        /// holder that ranks later gives way. Without it, the holder keeps
        /// the hold.
        claims: bool,
    },
    /// To a successor, from the former holder: with a certificate, "you
    /// hold this epoch"; without one, the handover did not gather a
    /// quorum: "ask now".
    TakeOver {
        /// The epoch after the one the sender held: the successor's, if a
        /// quorum voted for it.
        token: Stamp,
        /// The certificate of the successor's epoch.
        certificate: Option<Certificate>,
        /// The sender's state version: the successor holds only at this
        /// version or a newer one.
        version: u64,
        /// It answers the receiver's [`Back`](Self::Back): a receiver that
        /// no longer wants the hold lets it go.
        back: bool,
    },
}

/// How much a member wants the hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Wish {
    /// It does not want the hold, and releases what a voter keeps for it.
    Nothing,
    /// It makes one attempt: it takes the hold if nobody has it.
    Attempt,
    /// It wants the hold until it has it: a holder that ranks later gives
    /// way to it.
    Hold,
}

/// What membership says about a member's current lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Alive, or back with a refutation.
    Alive,
    /// Suspected, not declared: a voter treats it as alive.
    Suspect,
    /// Declared dead, or left: its lifetime is over.
    Dead,
}

/// Why a holder stopped acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// A newer epoch exists, or a majority of the voters no longer answers
    /// the holder's own.
    Superseded,
    /// A voter knows a newer state version than the holder's own: the
    /// holder's state is behind.
    Behind,
    /// Membership suspects this member.
    Suspected,
    /// No confirm round succeeded in [`HoldConfig::stop_after`] rounds.
    Unconfirmed,
    /// It released the hold.
    Released,
    /// It is handing the hold over to `successor`.
    HandingOver {
        /// The lifetime the hold goes to.
        successor: Holder,
    },
}

/// Something the caller should know about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HoldEvent {
    /// This member has the hold under `token` and may act from now on,
    /// sending the token and its certificate with every effect.
    Acquired {
        /// The epoch.
        token: Stamp,
        /// The votes of a quorum for it.
        certificate: Certificate,
    },
    /// A majority of the voters answered that `token` is still their newest
    /// and this member's.
    Confirmed {
        /// The epoch.
        token: Stamp,
    },
    /// This member must stop acting now.
    Stopped {
        /// The token it held.
        token: Stamp,
        /// Why.
        reason: StopReason,
    },
    /// A majority took a release of `token`: no voter of it keeps the
    /// hold for this member.
    Released {
        /// The token released.
        token: Stamp,
    },
    /// A quorum granted the next epoch to the successor.
    HandedOver {
        /// The token that was held.
        token: Stamp,
        /// The successor.
        successor: Holder,
        /// The successor's certificate.
        certificate: Certificate,
    },
    /// A handover did not gather a quorum for the successor: the hold was
    /// released instead, and the successor was told to ask.
    NotHandedOver {
        /// The token that was held.
        token: Stamp,
        /// The successor.
        successor: Holder,
    },
    /// A voter refused the attempt under way. An answer that does not count
    /// in the attempt, to an earlier round say, is none of these.
    Refused {
        /// Why.
        refusal: Refusal,
        /// The newest token the voter has granted. Of two voters that name
        /// different holders, the one with the newer token knows more.
        highest: Stamp,
    },
    /// A voter promised a move of the voter set ([`Refusal::Moving`]): the
    /// set grants and confirms nothing until the move is installed. Run a
    /// move of the set, which completes the one under way
    /// ([`Mover`]), then hand its moves to [`HoldCandidate::moved`].
    Moving,
}

/// What a candidate asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Send a request to a voter.
    Request(WorkerId, HoldRequest),
    /// Send a message to another candidate.
    Peer(WorkerId, PeerMessage),
    /// Report an event.
    Event(HoldEvent),
}

// ---------------------------------------------------------------------------
// Voter
// ---------------------------------------------------------------------------

/// A holder of record: a member and the incarnation of its lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Holder {
    /// The member.
    pub worker: WorkerId,
    /// Its incarnation when it was granted the hold.
    pub incarnation: Incarnation,
}

/// The part of a voter's state that must survive restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct VoterDurable {
    /// The newest token the voter has granted, or took in as one that may
    /// be granted already: its epoch counter.
    pub highest: Stamp,
    /// The member it granted `highest` to; `None` if it granted it to
    /// nobody.
    pub holder: Option<Holder>,
    /// The holder released `highest`.
    pub released: bool,
    /// The newest state version the voter knows of.
    pub version: u64,
    /// The tenures that may still be held besides the voter's own vote,
    /// newest first.
    pub open: Vec<OpenTenure>,
}

/// A voter's decision: the reply, and the state to store before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    /// The reply to send once `store` is stored.
    pub reply: HoldReply,
    /// The new durable state, if the decision changes it. Store it, hand it
    /// to [`HoldVoter::stored`], then send the reply; if it cannot be
    /// stored, send nothing.
    pub store: Option<VoterDurable>,
}

/// One voter of a hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct HoldVoter {
    durable: VoterDurable,
    /// What it keeps of moves of its voter set: durable as well.
    moving: MoveDurable,
    /// Members whose current lifetime membership declared dead or gone.
    dead: BTreeSet<WorkerId>,
    /// The incarnation each member is known to run now.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
}

impl HoldVoter {
    /// A voter that has never granted anything.
    pub fn new() -> Self {
        Self::default()
    }

    /// A voter restarted with the durable state it stored. It goes on at
    /// once; it learns membership's verdicts again from its caller.
    pub fn from_durable(durable: VoterDurable) -> Self {
        Self {
            durable,
            ..Self::default()
        }
    }

    /// The state stored.
    pub fn durable(&self) -> VoterDurable {
        self.durable.clone()
    }

    /// A voter restarted with the move state it stored as well.
    pub fn with_moving(mut self, moving: MoveDurable) -> Self {
        self.moving = moving;
        self
    }

    /// The move state stored.
    pub fn moving(&self) -> &MoveDurable {
        &self.moving
    }

    /// Takes in a move state that was stored: the `moving` of a
    /// [`MoveVote`], once it is on stable storage.
    pub fn stored_moving(&mut self, moving: MoveDurable) {
        self.moving = moving;
    }

    /// Decides on a move request, as [`decide`] says, for this voter pinned
    /// to `set`. Changes nothing.
    pub fn move_vote(
        &self,
        set: &[WorkerId],
        request: &MoveRequest,
        cx: &MoveContext<'_>,
    ) -> MoveVote {
        decide(&self.durable, &self.moving, set, request, cx)
    }

    /// Decides on a move request and stores at once; returns the answer
    /// and the set the voter is pinned to from now on, if it changes: for
    /// callers whose storage cannot fail, such as simulations.
    pub fn handle_move(
        &mut self,
        set: &[WorkerId],
        request: &MoveRequest,
        cx: &MoveContext<'_>,
    ) -> (MoveReply, Option<Vec<WorkerId>>) {
        let vote = self.move_vote(set, request, cx);
        if let Some(d) = vote.store {
            self.durable = d;
        }
        if let Some(m) = vote.moving {
            self.moving = m;
        }
        (vote.reply, vote.pin)
    }

    /// Takes in a state that was stored: the `store` of a [`Vote`], or of
    /// [`observe_version`](Self::observe_version), once it is on stable
    /// storage.
    pub fn stored(&mut self, durable: VoterDurable) {
        self.durable = durable;
    }

    /// The state to store if the voter learns of state version `version`
    /// on its own; `None` if it knows it already.
    pub fn observe_version(&self, version: u64) -> Option<VoterDurable> {
        (version > self.durable.version).then_some(VoterDurable {
            version,
            ..self.durable.clone()
        })
    }

    /// Takes in membership's verdict on `member`'s current lifetime.
    pub fn verdict(&mut self, member: WorkerId, verdict: Verdict) {
        match verdict {
            Verdict::Dead => {
                self.dead.insert(member);
            }
            Verdict::Alive | Verdict::Suspect => {
                self.dead.remove(&member);
            }
        }
    }

    /// Takes in that `member` runs incarnation `incarnation` now, as its
    /// link's handshake shows: a holder of record with another incarnation
    /// is a lifetime that is over.
    pub fn lifetime(&mut self, member: WorkerId, incarnation: Incarnation) {
        self.lifetimes.insert(member, incarnation);
    }

    /// The member this voter granted the hold to, if it holds it still:
    /// not released, and its lifetime not over as far as the voter knows.
    pub fn holding(&self) -> Option<Holder> {
        let d = &self.durable;
        d.holder.filter(|&h| !d.released && !self.over(h))
    }

    /// Whether `holder`'s lifetime is over, as far as this voter knows.
    fn over(&self, holder: Holder) -> bool {
        self.dead.contains(&holder.worker)
            || self
                .lifetimes
                .get(&holder.worker)
                .is_some_and(|&i| i != holder.incarnation)
    }

    /// Whether the voter would grant `candidate` a new token now.
    fn check(&self, candidate: WorkerId, version: u64) -> Result<(), Refusal> {
        let d = &self.durable;
        if version < d.version {
            return Err(Refusal::Behind { version: d.version });
        }
        if !d.released
            && let Some(h) = d.holder
            && h.worker != candidate
            && !self.over(h)
        {
            return Err(Refusal::Held { holder: h.worker });
        }
        match self.blocks(candidate) {
            Some(t) => Err(Refusal::Held {
                holder: t.holder.worker,
            }),
            None => Ok(()),
        }
    }

    /// The newest open tenure of another worker than `candidate` whose
    /// lifetime is not over. Each is named in turn: a candidate refused for
    /// it tells that worker, which holds the epoch or releases it.
    fn blocks(&self, candidate: WorkerId) -> Option<Tenure> {
        let open = self.durable.open.iter().map(|o| o.tenure);
        let mut alive = open.filter(|t| t.holder.worker != candidate && !self.over(t.holder));
        alive.next()
    }

    /// Whether `token` from this lifetime of `from` is the one this voter
    /// last granted.
    fn of_record(&self, from: WorkerId, round: RoundId, token: Stamp) -> bool {
        self.durable.highest == token
            && self.durable.holder
                == Some(Holder {
                    worker: from,
                    incarnation: round.incarnation,
                })
    }

    /// The decision on a grant of `token` to `from`, which the voter has not
    /// granted before.
    fn grant(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = &self.durable;
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        if let Err(r) = self.check(from, version) {
            return refused(r);
        }
        if token <= d.highest {
            return refused(Refusal::Stale);
        }
        self.granted(from, round, token, version)
    }

    /// The vote for `token`, newer than every token this voter granted.
    fn granted(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let holder = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        Vote {
            reply: HoldReply::Granted {
                round,
                token,
                holder,
            },
            store: Some(VoterDurable {
                highest: token,
                holder: Some(holder),
                released: false,
                version: self.durable.version.max(version),
                open: Vec::new(),
            }),
        }
    }

    /// The decision on a confirm of a token that is not this voter's vote.
    /// `shown` says whether the request carries a certificate, and whether
    /// it is valid: one that is not proves nothing, and is not asked for
    /// again.
    fn confirm(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        version: u64,
        shown: Option<bool>,
    ) -> Vote {
        let d = &self.durable;
        let proven = shown == Some(true);
        let unproven = match shown {
            None => Refusal::Unproven,
            Some(_) => Refusal::Superseded,
        };
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        let holder = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        if token > d.highest {
            // A grant that a majority gave without this voter: the confirm
            // asks for it, under the same checks as a grant that arrives
            // late. With the certificate, whatever an older epoch stands
            // for is over.
            if proven && version >= d.version {
                return self.granted(from, round, token, version);
            }
            let hidden = self.holding_besides(from).is_none() && self.blocks(from).is_some();
            return match hidden && version >= d.version {
                true => refused(unproven),
                false => self.grant(from, round, token, version),
            };
        }
        let tenure = Tenure { token, holder };
        let Some(&kept) = d.open.iter().find(|o| o.tenure == tenure) else {
            return refused(Refusal::Superseded);
        };
        // A newer epoch that was granted ends it: one this voter voted
        // for, or one whose certificate it saw.
        let newer = d.highest > token && self.holding().is_some()
            || (d.open.iter())
                .any(|o| o.proven && o.tenure.token > token && !self.over(o.tenure.holder));
        if newer {
            return refused(Refusal::Superseded);
        }
        if version < d.version {
            return refused(Refusal::Behind { version: d.version });
        }
        if !(kept.proven || proven) {
            return refused(unproven);
        }
        // The epoch was granted to this lifetime: every other tenure of it,
        // and every older one, is over, this voter's own vote as well.
        let newer = d.open.iter().filter(|o| o.tenure.token > token).copied();
        let next = VoterDurable {
            version,
            open: newer
                .chain([OpenTenure {
                    proven: true,
                    ..kept
                }])
                .collect(),
            released: d.released || d.highest <= token,
            ..d.clone()
        };
        let reply = match kept.signs {
            true => HoldReply::Granted {
                round,
                token,
                holder,
            },
            false => HoldReply::Confirmed {
                round,
                token,
                holder,
            },
        };
        Vote {
            reply,
            store: (next != *d).then_some(next),
        }
    }

    /// The worker other than `candidate` that this voter granted the hold
    /// to, if it holds it still.
    fn holding_besides(&self, candidate: WorkerId) -> Option<Holder> {
        self.holding().filter(|h| h.worker != candidate)
    }

    /// The decision on a grant or confirm of the token this voter granted
    /// to `from` already: yes, and the version raised, unless the holder's
    /// state is behind or it released the hold.
    fn again(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = &self.durable;
        let refusal = if d.released {
            Some(Refusal::Superseded)
        } else if version < d.version {
            Some(Refusal::Behind { version: d.version })
        } else {
            None
        };
        match refusal {
            Some(refusal) => Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal,
                    highest: d.highest,
                },
                store: None,
            },
            None => Vote {
                reply: HoldReply::Granted {
                    round,
                    token,
                    holder: Holder {
                        worker: from,
                        incarnation: round.incarnation,
                    },
                },
                store: self.observe_version(version),
            },
        }
    }

    /// Decides on `request` from candidate `from`. Changes nothing: the
    /// [`Vote`] says what to store before the reply leaves. A voter that
    /// promised a move of its set refuses everything with
    /// [`Refusal::Moving`]: no quorum of the set grants, confirms or
    /// releases anything once a quorum froze.
    ///
    /// `proven` says that the request is a confirm with a certificate of
    /// its token and its sender, and that the certificate is valid for the
    /// voter's set ([`Certificate::verify_along`]).
    pub fn vote(&self, from: WorkerId, request: &HoldRequest, proven: bool) -> Vote {
        let d = &self.durable;
        if self.moving.frozen() {
            let reply = match *request {
                HoldRequest::PreVote { round, .. } => HoldReply::PreVote {
                    round,
                    refusal: Some(Refusal::Moving),
                    highest: d.highest,
                },
                _ => HoldReply::Refused {
                    round: request.round(),
                    refusal: Refusal::Moving,
                    highest: d.highest,
                },
            };
            return Vote { reply, store: None };
        }
        match *request {
            HoldRequest::PreVote { round, version } => Vote {
                reply: HoldReply::PreVote {
                    round,
                    refusal: self.check(from, version).err(),
                    highest: d.highest,
                },
                store: None,
            },
            HoldRequest::Grant {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    // A copy of a grant already given.
                    self.again(from, round, token, version)
                } else {
                    self.grant(from, round, token, version)
                }
            }
            HoldRequest::Confirm {
                round,
                token,
                version,
                ref certificate,
            } => match self.of_record(from, round, token) {
                true => self.again(from, round, token, version),
                false => {
                    let shown = certificate.as_ref().map(|_| proven);
                    self.confirm(from, round, token, version, shown)
                }
            },
            HoldRequest::Release {
                round,
                token,
                successor,
                version,
            } => self.release(from, round, token, successor, version),
        }
    }

    /// The decision on a release of `token` by `from`, which hands the hold
    /// to `successor` if it names one.
    ///
    /// A handover grants the next epoch to the successor at once, unless
    /// its lifetime is over: then the voter only takes the release. A
    /// voter that knows a newer state version than the holder's refuses
    /// the handover, as it would refuse that version a grant, and keeps the
    /// hold as it is: the holder then releases it instead. A token
    /// this voter never granted, which a grant could still bring, it takes
    /// as granted and released, so that the grant, should it arrive, finds
    /// the token used.
    fn release(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        successor: Option<Holder>,
        version: u64,
    ) -> Vote {
        let d = &self.durable;
        let next = next_token(token);
        // A copy of a handover this voter applied: the same vote again.
        if let Some(s) = successor
            && d.highest == next
            && d.holder == Some(s)
            && !d.released
        {
            return Vote {
                reply: HoldReply::Granted {
                    round,
                    token: next,
                    holder: s,
                },
                store: None,
            };
        }
        let refused = |refusal| Vote {
            reply: HoldReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        let me = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        // The open tenures it lets go of: up to the token, as of a grant.
        let ends = |o: &OpenTenure| o.tenure.holder == me && o.tenure.token <= token;
        let open: Vec<OpenTenure> = d.open.iter().filter(|o| !ends(o)).copied().collect();
        let kept = d.open.iter().any(|o| ends(o) && o.tenure.token == token);
        let voted = self.of_record(from, round, token)
            || (token > d.highest && self.check(from, u64::MAX).is_ok());
        if let Some(s) = successor.filter(|_| voted || kept) {
            if version < d.version {
                return refused(Refusal::Behind { version: d.version });
            }
            if !self.over(s) {
                // The next epoch is a grant like any other: it needs every
                // other tenure to be over.
                let blocks = self
                    .holding_besides(from)
                    .or_else(|| self.blocks(from).map(|t| t.holder));
                if let Some(h) = blocks {
                    return refused(Refusal::Held { holder: h.worker });
                }
                if next <= d.highest {
                    return refused(Refusal::Superseded);
                }
                return Vote {
                    reply: HoldReply::Granted {
                        round,
                        token: next,
                        holder: s,
                    },
                    store: Some(VoterDurable {
                        highest: next,
                        holder: Some(s),
                        released: false,
                        version: d.version,
                        open: Vec::new(),
                    }),
                };
            }
        }
        let released = if voted {
            VoterDurable {
                highest: token,
                holder: Some(me),
                released: true,
                version: d.version,
                open,
            }
        } else if open.len() < d.open.len() {
            VoterDurable { open, ..d.clone() }
        } else {
            return refused(Refusal::Superseded);
        };
        Vote {
            reply: HoldReply::Released { round },
            store: (released != *d).then_some(released),
        }
    }

    /// Decides on `request`, stores at once and returns the reply: for
    /// callers whose storage cannot fail, such as simulations.
    pub fn handle(&mut self, from: WorkerId, request: &HoldRequest) -> HoldReply {
        self.handle_proven(from, request, false)
    }

    /// As [`handle`](Self::handle), with `proven` as [`vote`](Self::vote)
    /// takes it.
    pub fn handle_proven(
        &mut self,
        from: WorkerId,
        request: &HoldRequest,
        proven: bool,
    ) -> HoldReply {
        let vote = self.vote(from, request, proven);
        if let Some(durable) = vote.store {
            self.stored(durable);
        }
        vote.reply
    }
}

// ---------------------------------------------------------------------------
// Candidate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Round {
    id: RoundId,
    /// Rounds since it started.
    age: u64,
    /// Rounds since it was last sent.
    quiet: u64,
    yes: BTreeSet<WorkerId>,
    no: BTreeSet<WorkerId>,
    /// Members that voters named as holders in refusals, each with the
    /// newest epoch a voter that named it keeps for it.
    held_by: BTreeMap<WorkerId, Stamp>,
    /// The votes among the yes answers, for a certificate.
    votes: Vec<SignedVote>,
    /// The incarnation of each voter whose answer counts.
    lives: BTreeMap<WorkerId, Incarnation>,
    /// The voters that asked for the certificate: what is sent to them
    /// carries it.
    shown: BTreeSet<WorkerId>,
}

impl Round {
    fn new(id: RoundId) -> Self {
        Self {
            id,
            age: 0,
            quiet: 0,
            yes: BTreeSet::new(),
            no: BTreeSet::new(),
            held_by: BTreeMap::new(),
            votes: Vec::new(),
            lives: BTreeMap::new(),
            shown: BTreeSet::new(),
        }
    }

    fn answered(&self, voter: WorkerId) -> bool {
        self.yes.contains(&voter) || self.no.contains(&voter)
    }

    /// Drops the answer of `voter`, signed by `key`, if one from a
    /// lifetime before `incarnation` counts: a recovery ended it.
    fn fence(&mut self, voter: WorkerId, key: Option<VoterKey>, incarnation: Incarnation) {
        if self.lives.get(&voter).is_none_or(|&l| l >= incarnation) {
            return;
        }
        self.lives.remove(&voter);
        self.yes.remove(&voter);
        self.no.remove(&voter);
        if let Some(key) = key {
            self.votes.retain(|v| v.seal.key != key);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum State {
    /// Not holding; an attempt starts once `wait` more rounds have passed.
    Idle { wait: u64 },
    /// Asking whether a majority would grant.
    PreVote { round: Round },
    /// Asking a majority to grant `token`.
    Grant { round: Round, token: Stamp },
    /// Holding `token` under `certificate`; `unconfirmed` rounds since the
    /// grant or the last successful confirm; a confirm round, if one is
    /// under way.
    Holding {
        token: Stamp,
        certificate: Certificate,
        /// The votes for the token so far, toward a certificate of the
        /// voters that the hold is on now, if `certificate` is of a set it
        /// moved on from.
        renewal: Vec<SignedVote>,
        unconfirmed: u64,
        confirm: Option<Round>,
    },
    /// Releasing `token`, or handing it over to `successor`; then idle for
    /// `then` rounds.
    Releasing {
        round: Round,
        token: Stamp,
        successor: Option<Holder>,
        then: u64,
    },
}

/// One member that may have the hold.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HoldCandidate {
    id: WorkerId,
    config: HoldConfig,
    rank: u32,
    incarnation: Incarnation,
    version: u64,
    /// The newest token it has seen.
    highest: Stamp,
    /// The newest token it asked for, or was handed.
    last: Option<Stamp>,
    /// A voter may keep a token for this member, up to this one, that it
    /// does not hold: once idle, it releases it.
    stray: Option<Stamp>,
    /// How much the member wants the hold.
    wish: Wish,
    /// A handover that reached it while its pre-vote was reading the
    /// voters: it is taken once enough of them answered to show no newer
    /// epoch.
    pending: Option<(Stamp, Certificate)>,
    /// The newest epoch it has held.
    held: Option<Stamp>,
    /// The newest token it released or gave up: a handover of this token
    /// or an older one, arriving late, is not taken.
    let_go: Option<Stamp>,
    /// The handover under way answers a `back`.
    answers_back: bool,
    /// The newest epoch it handed to a successor: the successor's, never
    /// this member's to release.
    handed: Option<Stamp>,
    /// The voters' keys, as their signed answers showed them.
    keys: BTreeMap<WorkerId, VoterKey>,
    /// Keys whose owners a proof shows to have lied: their answers count
    /// for nothing.
    evicted: BTreeSet<VoterKey>,
    /// The moves that brought the hold to the voters of `config`, oldest
    /// first: a holder sends them with its certificate.
    moves: Vec<MoveCertificate>,
    /// The voters' lifetimes, and the recoveries that ended some.
    fencing: Fencing,
    next_round: u64,
    state: State,
}

impl HoldCandidate {
    /// A candidate on worker `id`, in its lifetime `incarnation`, with
    /// succession rank `rank` (0 is the most preferred). Its first attempt
    /// comes after `rank × step` rounds.
    pub fn new(id: WorkerId, incarnation: Incarnation, config: HoldConfig, rank: u32) -> Self {
        let wait = u64::from(rank) * config.step;
        Self {
            id,
            config,
            rank,
            incarnation,
            version: 0,
            highest: Stamp::default(),
            last: None,
            stray: None,
            wish: Wish::Hold,
            pending: None,
            held: None,
            let_go: None,
            answers_back: false,
            handed: None,
            keys: BTreeMap::new(),
            evicted: BTreeSet::new(),
            moves: Vec::new(),
            fencing: Fencing::default(),
            next_round: 0,
            state: State::Idle { wait },
        }
    }

    /// The worker this candidate runs on.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// This candidate's lifetime: the holder a grant to it names.
    pub fn lifetime(&self) -> Holder {
        Holder {
            worker: self.id,
            incarnation: self.incarnation,
        }
    }

    /// The candidate's succession rank.
    pub fn rank(&self) -> u32 {
        self.rank
    }

    /// Takes a new succession rank, when the view changed: a holder that
    /// took the hold while it ranked first in a smaller view hands it to a
    /// better-ranked candidate's `back` once it ranks below it.
    pub fn set_rank(&mut self, rank: u32) {
        self.rank = rank;
    }

    /// The candidate's hold configuration.
    pub fn config(&self) -> &HoldConfig {
        &self.config
    }

    /// The candidate's state version.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Raises the state version reported to voters.
    pub fn set_version(&mut self, version: u64) {
        self.version = self.version.max(version);
    }

    /// The newest token this candidate has seen.
    pub fn highest(&self) -> Stamp {
        self.highest
    }

    /// The voters' keys that their signed answers have shown so far.
    pub fn voter_keys(&self) -> &BTreeMap<WorkerId, VoterKey> {
        &self.keys
    }

    /// Takes over what an earlier candidate of the same lifetime knew: its
    /// round numbers, so that a late reply to one of its rounds never
    /// matches one of this candidate's, the newest token it saw, the last
    /// token it asked for, which it releases when asked to, the newest
    /// epoch it held, the tokens it let go, the voters' keys and the keys
    /// it evicted.
    pub fn continue_from(&mut self, earlier: &HoldCandidate) {
        self.next_round = self.next_round.max(earlier.next_round);
        self.highest = self.highest.max(earlier.highest);
        self.last = self.last.max(earlier.last);
        self.stray = self.stray.max(earlier.stray);
        self.wish = earlier.wish;
        self.held = self.held.max(earlier.held);
        self.let_go = self.let_go.max(earlier.let_go);
        self.handed = self.handed.max(earlier.handed);
        self.version = self.version.max(earlier.version);
        for (&w, &k) in &earlier.keys {
            self.keys.entry(w).or_insert(k);
        }
        self.evicted.extend(earlier.evicted.iter().copied());
        if earlier.moves.len() > self.moves.len() {
            self.moves.clone_from(&earlier.moves);
        }
    }

    /// Takes in that the next reply from voter `from` comes from its
    /// incarnation `incarnation`, and names the recoveries `recovered`
    /// that the voter recorded. A reply from a voter's lifetime that a
    /// known recovery ended counts for nothing, and one counted in the
    /// round under way is dropped: before it lost its state, the voter may
    /// have answered what it no longer knows of. Callers that never pass
    /// lifetimes count every reply.
    pub fn lifetime_of(
        &mut self,
        from: WorkerId,
        incarnation: Incarnation,
        recovered: &[(WorkerId, Incarnation)],
    ) {
        let new = self.fencing.learn(from, incarnation, recovered);
        let keys = self.keys.clone();
        if let Some(round) = self.round_mut() {
            for (voter, inc) in new {
                round.fence(voter, keys.get(&voter).copied(), inc);
            }
        }
    }

    /// The moves that brought the hold to this candidate's voters.
    pub fn moves(&self) -> &[MoveCertificate] {
        &self.moves
    }

    /// Takes the moves `chain` of the hold's voter set, oldest first, which
    /// a [`Mover`] installed or a voter named. Moves of one hold form one
    /// chain: a set moves once, to the one set a quorum of it sealed, so
    /// two chains are one the prefix of the other, and the longer is kept.
    /// If the chain moves on from this candidate's set, the candidate uses
    /// the set it ends at from now on, and sends the current round to its
    /// voters. A holder keeps its epoch and confirms it there; its
    /// certificate carries the moves, so that a fence pinned to an earlier
    /// set takes it. A chain that does not verify, or that does not pass
    /// through this candidate's set, changes nothing.
    pub fn moved(&mut self, chain: Vec<MoveCertificate>) -> Vec<Output> {
        let c = &self.config;
        let Some(first) = chain.first() else {
            return Vec::new();
        };
        let through = first.from == c.voters || chain.iter().any(|m| m.to == c.voters);
        if !through || chain.len() <= self.moves.len() {
            return Vec::new();
        }
        let Ok(end) = follow(&chain, &first.from, &c.instance, c.faults, c.scheme) else {
            return Vec::new();
        };
        self.moves = chain;
        let moves = self.moves.clone();
        if let State::Holding {
            certificate,
            renewal,
            ..
        } = &mut self.state
        {
            certificate.moves = moves;
            renewal.clear();
        }
        if end == self.config.voters {
            return Vec::new();
        }
        self.config.voters = end;
        // The round under way starts again on the new set, under a new
        // id: no answer from the old set counts there.
        let id = self.next_id();
        if let Some(round) = self.round_mut() {
            *round = Round::new(id);
        }
        self.send_round()
    }

    /// Says how much the member wants the hold. One that wants nothing
    /// releases what a voter keeps for it when a contender says so; any
    /// other asks for the hold instead.
    pub fn set_wish(&mut self, wish: Wish) {
        self.wish = wish;
    }

    /// The token under which this member may act, if it has the hold.
    /// Check it before every action.
    pub fn holding(&self) -> Option<Stamp> {
        match self.state {
            State::Holding { token, .. } => Some(token),
            _ => None,
        }
    }

    /// The certificate of the token this member holds, if it has the
    /// hold: send it with every effect.
    pub fn certificate(&self) -> Option<&Certificate> {
        match &self.state {
            State::Holding { certificate, .. } => Some(certificate),
            _ => None,
        }
    }

    /// Whether the candidate is idle: not asking, holding or releasing.
    pub fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle { .. })
    }

    /// Whether an attempt (a pre-vote or grant round) is under way.
    pub fn is_attempting(&self) -> bool {
        matches!(self.state, State::PreVote { .. } | State::Grant { .. })
    }

    /// Whether a release or handover is under way.
    pub fn is_releasing(&self) -> bool {
        matches!(self.state, State::Releasing { .. })
    }

    /// Whether a handover is under way: a round that ends, voted or not,
    /// unlike a release, which runs until a quorum took it.
    pub fn is_handing_over(&self) -> bool {
        matches!(
            self.state,
            State::Releasing {
                successor: Some(_),
                ..
            }
        )
    }

    /// Whether a confirm round is under way.
    pub fn is_confirming(&self) -> bool {
        matches!(
            self.state,
            State::Holding {
                confirm: Some(_),
                ..
            }
        )
    }

    fn wait(&self) -> u64 {
        u64::from(self.rank) * self.config.step
    }

    fn after_failure(&self) -> u64 {
        self.config.retry + self.wait()
    }

    fn next_id(&mut self) -> RoundId {
        self.next_round += 1;
        RoundId {
            incarnation: self.incarnation,
            seq: self.next_round,
        }
    }

    fn new_round(&mut self) -> Round {
        let id = self.next_id();
        Round::new(id)
    }

    fn request(&self) -> Option<(&Round, HoldRequest)> {
        let version = self.version;
        Some(match &self.state {
            State::Idle { .. } | State::Holding { confirm: None, .. } => return None,
            State::PreVote { round } => (
                round,
                HoldRequest::PreVote {
                    round: round.id,
                    version,
                },
            ),
            State::Grant { round, token } => (
                round,
                HoldRequest::Grant {
                    round: round.id,
                    token: *token,
                    version,
                },
            ),
            State::Holding {
                token,
                confirm: Some(round),
                ..
            } => (
                round,
                HoldRequest::Confirm {
                    round: round.id,
                    token: *token,
                    version,
                    certificate: None,
                },
            ),
            State::Releasing {
                round,
                token,
                successor,
                ..
            } => (
                round,
                HoldRequest::Release {
                    round: round.id,
                    token: *token,
                    successor: *successor,
                    version: self.version,
                },
            ),
        })
    }

    fn round_mut(&mut self) -> Option<&mut Round> {
        match &mut self.state {
            State::PreVote { round }
            | State::Grant { round, .. }
            | State::Releasing { round, .. }
            | State::Holding {
                confirm: Some(round),
                ..
            } => Some(round),
            _ => None,
        }
    }

    /// Sends the current round's request to every voter that has not
    /// answered it.
    fn send_round(&self) -> Vec<Output> {
        let Some((round, request)) = self.request() else {
            return Vec::new();
        };
        self.config
            .voters
            .iter()
            .filter(|&&v| !round.answered(v))
            .map(|&v| Output::Request(v, self.shown_to(v, round, &request)))
            .collect()
    }

    /// The request for voter `to`: with the certificate if it asked for it.
    fn shown_to(&self, to: WorkerId, round: &Round, request: &HoldRequest) -> HoldRequest {
        let mut request = request.clone();
        if let HoldRequest::Confirm { certificate, .. } = &mut request
            && round.shown.contains(&to)
        {
            *certificate = self.certificate().cloned();
        }
        request
    }

    fn start_attempt(&mut self) -> Vec<Output> {
        let round = self.new_round();
        self.state = State::PreVote { round };
        self.send_round()
    }

    fn start_confirm(&mut self) -> Vec<Output> {
        let round = self.new_round();
        if let State::Holding { confirm, .. } = &mut self.state {
            *confirm = Some(round);
        }
        self.send_round()
    }

    /// Releases `token` to every voter, or hands it over to `successor` if
    /// given, then waits `then` rounds.
    fn start_release(&mut self, token: Stamp, successor: Option<Holder>, then: u64) -> Vec<Output> {
        if self.stray.is_some_and(|s| token >= s) {
            self.stray = None;
        }
        self.let_go = self.let_go.max(Some(token));
        let round = self.new_round();
        self.state = State::Releasing {
            round,
            token,
            successor,
            then,
        };
        self.send_round()
    }

    /// The newest token this candidate asked for or was handed, or
    /// `token` if newer: the newest it knows a voter may keep for it.
    fn last_token(&self, token: Stamp) -> Stamp {
        self.last.map_or(token, |t| t.max(token))
    }

    /// The token to release when giving up what this candidate may hold at
    /// some voter: [`last_token`](Self::last_token). A voter that keeps an
    /// older one of this lifetime takes the newer release over it.
    ///
    /// The epoch it last handed over is the successor's: released here, it
    /// would make a voter that missed the handover take that epoch as this
    /// member's, and refuse the successor's confirms. It releases its own
    /// epoch instead. (The hint it sends in a `back` stays the newest it
    /// knows: a successor that never heard of its handover releases it on
    /// that hint.)
    fn release_token(&self, token: Stamp) -> Stamp {
        let t = self.last_token(token);
        match (self.handed, self.last) {
            (Some(h), Some(last)) if t == h && last < h => last,
            _ => t,
        }
    }

    /// Decides a handover held back while the pre-vote reads the voters,
    /// once more voters answered than may refuse a grant: those answers
    /// meet every quorum that granted an epoch, so they show the newest.
    /// The handover is taken if none is newer, and is the hold's outputs;
    /// otherwise it is kept to be released, and the attempt goes on.
    fn settle_pending(&mut self) -> Option<Vec<Output>> {
        let State::PreVote { round } = &self.state else {
            return None;
        };
        let most_no = self.config.voters.len() - self.config.quorum();
        if round.yes.len() + round.no.len() <= most_no {
            return None;
        }
        let (t, c) = self.pending.take()?;
        if self.highest <= t {
            return Some(self.hold(t, c));
        }
        self.stray = self.stray.max(Some(t));
        None
    }

    /// A failed attempt: tells the holders that blocked it that this
    /// candidate is back, and releases what a grant round may have left at
    /// voters.
    fn fail_attempt(&mut self) -> Vec<Output> {
        if let Some((t, _)) = self.pending.take() {
            self.stray = self.stray.max(Some(t));
        }
        let then = self.after_failure();
        let state = std::mem::replace(&mut self.state, State::Idle { wait: then });
        let (round, token) = match state {
            State::PreVote { round } => (round, None),
            State::Grant { round, token } => (round, Some(token)),
            other => {
                self.state = other;
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        // Each holder named is told the epoch that the voters naming it
        // keep for it: if it does not hold, it releases that epoch, and
        // never a newer one that a voter which missed a handover would
        // take from it in the successor's way.
        // A member that gave up meanwhile says nothing.
        let claims = self.wish == Wish::Hold;
        let mut claimed = false;
        let named = round.held_by.iter().filter(|&(&h, _)| h != self.id);
        for (&h, &kept) in named.filter(|_| self.wish > Wish::Nothing) {
            let back = PeerMessage::Back {
                rank: self.rank,
                version: self.version,
                incarnation: self.incarnation,
                token: kept,
                claims,
            };
            out.push(Output::Peer(h, back));
            claimed = claims;
        }
        match (token, self.stray) {
            // A holder that takes the claim hands over the epoch after its
            // own, which is the one asked for here as a rule: released now,
            // it would void the handover at every voter it reaches. It is
            // kept instead, and released when an attempt fails again or the
            // member no longer wants the hold; a take-over of it, or of a
            // newer epoch, makes it this member's own. One kept before is
            // released now, with this one.
            (Some(token), None) if claimed => {
                self.stray = Some(self.release_token(token));
            }
            (Some(token), _) => {
                let last = self.release_token(token);
                out.extend(self.start_release(last, None, then));
            }
            (None, Some(stray)) => {
                out.extend(self.start_release(stray, None, then));
            }
            _ => {}
        }
        out
    }

    /// The candidate is idle again after a release round: if a voter may
    /// still keep a token for it, that token is released.
    fn released(&mut self, then: u64) -> Vec<Output> {
        self.state = State::Idle { wait: then };
        match self.stray {
            Some(stray) => self.start_release(stray, None, then),
            None => Vec::new(),
        }
    }

    /// Stops holding `token` for `reason`, and releases it: then it waits
    /// `then` rounds before it asks again.
    fn stop(&mut self, token: Stamp, reason: StopReason, then: u64) -> Vec<Output> {
        let mut out = vec![Output::Event(HoldEvent::Stopped { token, reason })];
        let last = self.release_token(token);
        out.extend(self.start_release(last, None, then));
        out
    }

    /// Drives the candidate by one of its own rounds: attempts, confirms,
    /// resends, and giving up rounds that no majority answers. Call it at
    /// the pace of the member's loop; the pace decides nothing but how soon
    /// things happen.
    pub fn tick(&mut self) -> Vec<Output> {
        let resend = self.config.resend;
        let attempt = self.config.attempt;
        match &mut self.state {
            State::Idle { wait } => {
                if *wait == 0 {
                    return self.start_attempt();
                }
                *wait -= 1;
                Vec::new()
            }
            State::PreVote { round } | State::Grant { round, .. } => {
                round.age += 1;
                if round.age >= attempt {
                    return self.fail_attempt();
                }
                self.resend_due(resend)
            }
            // A handover not voted within the round becomes a release. A
            // release has no deadline: it is resent to the voters that
            // have not taken it until a quorum has.
            State::Releasing {
                round,
                successor: Some(_),
                ..
            } => {
                round.age += 1;
                if round.age >= attempt {
                    return self.release_failed();
                }
                self.resend_due(resend)
            }
            State::Releasing { round, .. } => {
                round.age += 1;
                self.resend_due(resend)
            }
            State::Holding {
                token,
                unconfirmed,
                confirm,
                ..
            } => {
                let token = *token;
                *unconfirmed += 1;
                let stop_after = self.config.stop_after;
                if stop_after > 0 && *unconfirmed > stop_after {
                    let then = self.after_failure();
                    return self.stop(token, StopReason::Unconfirmed, then);
                }
                let every = self.config.confirm_every;
                if let Some(round) = confirm {
                    // A voter that refused may answer otherwise now, such
                    // as one that named a holder which has since released:
                    // after an attempt's rounds, every voter is asked again.
                    round.age += 1;
                    if round.age >= attempt {
                        return self.start_confirm();
                    }
                    self.resend_due(resend)
                } else if every > 0 && *unconfirmed >= every {
                    self.start_confirm()
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// A release or handover round that no quorum took. A release is left
    /// as it is: a voter that still names this member hears of it again
    /// from the next contender's `back`. A handover that no quorum took
    /// becomes a release, and the successor is told to ask.
    fn release_failed(&mut self) -> Vec<Output> {
        let State::Releasing {
            token,
            successor,
            then,
            ..
        } = self.state
        else {
            return Vec::new();
        };
        match successor {
            None => self.released(then),
            Some(s) => {
                let mut out = vec![
                    Output::Event(HoldEvent::NotHandedOver {
                        token,
                        successor: s,
                    }),
                    Output::Peer(
                        s.worker,
                        PeerMessage::TakeOver {
                            token: next_token(token),
                            certificate: None,
                            version: self.version,
                            back: self.answers_back,
                        },
                    ),
                ];
                out.extend(self.start_release(token, None, then));
                out
            }
        }
    }

    /// The current request again to the voters that have not answered, if
    /// it has gone unanswered for `resend` rounds.
    fn resend_due(&mut self, resend: u64) -> Vec<Output> {
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        round.quiet += 1;
        if round.quiet < resend {
            return Vec::new();
        }
        round.quiet = 0;
        self.send_round()
    }

    /// Asks every voter whose key this candidate does not know yet for a
    /// pre-vote, in a round of its own: the signed answers show the keys
    /// ([`voter_keys`](Self::voter_keys)), and count toward nothing else.
    pub fn probe(&mut self) -> Vec<Output> {
        let round = self.next_id();
        let request = HoldRequest::PreVote {
            round,
            version: self.version,
        };
        self.config
            .voters
            .iter()
            .filter(|v| !self.keys.contains_key(v))
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    /// Stops counting the answers signed by `key`, whose owner a proof
    /// shows to have lied. Certificates are checked without its votes.
    pub fn evict(&mut self, key: VoterKey) {
        self.evicted.insert(key);
    }

    /// Whether `certificate` shows that a quorum of this hold's voters,
    /// none of them evicted, granted its epoch to its holder.
    pub fn certified(&self, certificate: &Certificate) -> bool {
        let c = &self.config;
        let honest = Certificate {
            votes: certificate
                .votes
                .iter()
                .filter(|v| !self.evicted.contains(&v.key))
                .copied()
                .collect(),
            ..certificate.clone()
        };
        honest
            .verify_along(&c.instance, &c.voters, &self.moves, c.faults, c.scheme)
            .is_ok()
    }

    /// Takes a vote for the token held toward a certificate that the voters
    /// the hold is on now sign, if the one it has is of a set it moved on
    /// from: a fence that pinned the new set takes no other. The votes may
    /// come in any confirm round.
    fn renew(&mut self, vote: SignedVote) {
        let quorum = self.config.quorum();
        let (voters, scheme) = (&self.config.voters, self.config.scheme);
        let State::Holding {
            token,
            certificate,
            renewal,
            ..
        } = &mut self.state
        else {
            return;
        };
        let mut signed = certificate.votes.iter().map(|v| scheme.owner(&v.key));
        let here = certificate.votes.len() >= quorum && signed.all(|w| voters.contains(&w));
        if here || vote.token != *token || vote.holder != certificate.holder {
            return;
        }
        if renewal.iter().all(|v| v.seal.key != vote.seal.key) {
            renewal.push(vote);
        }
        if renewal.len() >= quorum {
            let votes = std::mem::take(renewal);
            *certificate = Certificate::from_votes(*token, vote.holder, votes);
            certificate.moves.clone_from(&self.moves);
        }
    }

    /// Handles a signed reply from voter `from`. Replies from non-voters,
    /// signed by a key that is not the sender's, that do not verify, from
    /// an evicted key, to other rounds, or repeated, are ignored.
    pub fn handle(&mut self, from: WorkerId, signed: SignedReply) -> Vec<Output> {
        let c = &self.config;
        if c.voters.binary_search(&from).is_err()
            || self.evicted.contains(&signed.key)
            || c.scheme.owner(&signed.key) != from
            || !signed.verify(self.id, &c.instance, c.scheme)
        {
            return Vec::new();
        }
        let life = self.fencing.current(from);
        if !self.fencing.counts(from, life) {
            return Vec::new();
        }
        self.keys.insert(from, signed.key);
        let reply = signed.reply;
        // A frozen voter says nothing of this candidate: the round waits
        // for the move, and the caller runs one. A refusal of an earlier
        // round, perhaps on a set that moved since, says nothing.
        if let HoldReply::PreVote {
            refusal: Some(Refusal::Moving),
            highest,
            ..
        }
        | HoldReply::Refused {
            refusal: Refusal::Moving,
            highest,
            ..
        } = reply
        {
            self.highest = self.highest.max(highest);
            let current = self
                .round_mut()
                .is_some_and(|round| round.id == reply.round());
            return if current {
                vec![Output::Event(HoldEvent::Moving)]
            } else {
                Vec::new()
            };
        }
        if let HoldReply::PreVote { highest, .. } | HoldReply::Refused { highest, .. } = reply {
            self.highest = self.highest.max(highest);
        }
        if self.answers_older_copy(&reply) {
            // The voter's version is one this candidate has reached: the
            // refusal answers an older copy of the request, sent before the
            // version rose. The voter stays unanswered, so the current copy
            // is sent to it again.
            return Vec::new();
        }
        if let Some(vote) = signed.vote() {
            self.renew(vote);
        }
        if let Some(out) = self.show(from, &reply) {
            return out;
        }
        let behind = self.is_behind(&reply);
        let me = self.lifetime();
        let ok = match (&self.state, &reply) {
            (State::PreVote { .. }, HoldReply::PreVote { refusal, .. }) => refusal.is_none(),
            (
                State::Grant { token, .. } | State::Holding { token, .. },
                HoldReply::Granted {
                    token: t,
                    holder: h,
                    ..
                },
            )
            | (
                State::Holding { token, .. },
                HoldReply::Confirmed {
                    token: t,
                    holder: h,
                    ..
                },
            ) => t == token && *h == me,
            // A voter that refuses a release as superseded keeps no grant
            // of the epoch for this member: it has taken the release too.
            (
                State::Releasing {
                    successor: None, ..
                },
                HoldReply::Released { .. }
                | HoldReply::Refused {
                    refusal: Refusal::Superseded,
                    ..
                },
            ) => true,
            (
                State::Releasing {
                    token,
                    successor: Some(s),
                    ..
                },
                HoldReply::Granted {
                    token: t,
                    holder: h,
                    ..
                },
            ) => *t == next_token(*token) && h == s,
            _ => false,
        };
        // A voter that lost its state may yet recover one that keeps a
        // grant for this member: a release asks it again.
        let unanswered = matches!(
            (&self.state, &reply),
            (
                State::Releasing {
                    successor: None,
                    ..
                },
                HoldReply::Refused {
                    refusal: Refusal::Recovering,
                    ..
                },
            )
        );
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        if round.id != reply.round() || round.answered(from) || unanswered {
            return Vec::new();
        }
        if let HoldReply::PreVote {
            refusal: Some(Refusal::Held { holder }),
            highest,
            ..
        }
        | HoldReply::Refused {
            refusal: Refusal::Held { holder },
            highest,
            ..
        } = reply
        {
            let kept = round.held_by.entry(holder).or_default();
            *kept = (*kept).max(highest);
        }
        round.lives.insert(from, life);
        if ok {
            round.yes.insert(from);
            if let Some(vote) = signed.vote() {
                round.votes.push(vote);
            }
        } else {
            round.no.insert(from);
        }
        let mut out = match reply {
            HoldReply::PreVote {
                refusal: Some(refusal),
                highest,
                ..
            }
            | HoldReply::Refused {
                refusal, highest, ..
            } if self.is_attempting() => {
                vec![Output::Event(HoldEvent::Refused { refusal, highest })]
            }
            _ => Vec::new(),
        };
        out.extend(self.tally(behind));
        out
    }

    /// Shows the certificate to a voter that asked for it in the confirm
    /// round under way: the confirm goes to it again, and the voter has not
    /// answered yet. `None` if `reply` is another answer.
    fn show(&mut self, to: WorkerId, reply: &HoldReply) -> Option<Vec<Output>> {
        let HoldReply::Refused {
            round: id,
            refusal: Refusal::Unproven,
            ..
        } = *reply
        else {
            return None;
        };
        let round = self.round_mut().filter(|r| r.id == id);
        if !round.is_some_and(|r| r.shown.insert(to)) {
            return Some(Vec::new());
        }
        let (round, request) = self.request()?;
        Some(vec![Output::Request(
            to,
            self.shown_to(to, round, &request),
        )])
    }

    /// Goes on from the answers that the round under way has so far, the
    /// last of which was `behind` or not.
    fn tally(&mut self, behind: bool) -> Vec<Output> {
        let quorum = self.config.quorum();
        let most_no = self.config.voters.len() - quorum;
        let me = self.lifetime();
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        let (yes, no) = (round.yes.len(), round.no.len());
        let votes = round.votes.clone();
        match &self.state {
            // A voter knows a newer state version: a grant under this one
            // would be stopped at the first confirm, so the attempt ends
            // until the candidate's version catches up.
            State::PreVote { .. } | State::Grant { .. } if behind => self.fail_attempt(),
            // A voter knows a newer state version than this member's: the
            // successor would be refused at its first confirm, so the hold
            // is released instead, and the successor asks.
            State::Releasing {
                successor: Some(_), ..
            } if behind => self.release_failed(),
            State::PreVote { .. } => {
                if let Some(out) = self.settle_pending() {
                    return out;
                }
                if yes >= quorum {
                    let floor = self.last_token(self.highest).max(self.highest);
                    let token = next_token(floor);
                    self.last = Some(token);
                    let round = self.new_round();
                    self.state = State::Grant { round, token };
                    self.send_round()
                } else if no > most_no {
                    self.fail_attempt()
                } else {
                    Vec::new()
                }
            }
            State::Grant { token, .. } => {
                let token = *token;
                if yes >= quorum {
                    let certificate = Certificate::from_votes(token, me, votes);
                    self.hold(token, certificate)
                } else if no > most_no {
                    self.fail_attempt()
                } else {
                    Vec::new()
                }
            }
            State::Holding { token, .. } => {
                let token = *token;
                if behind {
                    let then = self.after_failure();
                    self.stop(token, StopReason::Behind, then)
                } else if yes >= quorum {
                    if let State::Holding {
                        unconfirmed,
                        confirm,
                        ..
                    } = &mut self.state
                    {
                        (*unconfirmed, *confirm) = (0, None);
                    }
                    vec![Output::Event(HoldEvent::Confirmed { token })]
                } else if no > most_no {
                    let then = self.after_failure();
                    self.stop(token, StopReason::Superseded, then)
                } else {
                    Vec::new()
                }
            }
            State::Releasing {
                token,
                successor,
                then,
                ..
            } => {
                let (token, successor, then) = (*token, *successor, *then);
                if yes >= quorum {
                    let mut out = match successor {
                        Some(s) => {
                            let next = next_token(token);
                            let certificate = Certificate::from_votes(next, s, votes);
                            vec![
                                Output::Peer(
                                    s.worker,
                                    PeerMessage::TakeOver {
                                        token: next,
                                        certificate: Some(certificate.clone()),
                                        version: self.version,
                                        back: self.answers_back,
                                    },
                                ),
                                Output::Event(HoldEvent::HandedOver {
                                    token,
                                    successor: s,
                                    certificate,
                                }),
                            ]
                        }
                        None => vec![Output::Event(HoldEvent::Released { token })],
                    };
                    out.extend(self.released(then));
                    out
                } else if no > most_no {
                    self.release_failed()
                } else {
                    Vec::new()
                }
            }
            State::Idle { .. } => Vec::new(),
        }
    }

    /// Holds `token` under `certificate` from now on.
    fn hold(&mut self, token: Stamp, mut certificate: Certificate) -> Vec<Output> {
        if certificate.moves.is_empty() {
            certificate.moves.clone_from(&self.moves);
        }
        self.stray = self.stray.filter(|&s| s > token);
        self.last = self.last.max(Some(token));
        self.highest = self.highest.max(token);
        self.held = self.held.max(Some(token));
        self.state = State::Holding {
            token,
            certificate: certificate.clone(),
            renewal: Vec::new(),
            unconfirmed: 0,
            confirm: None,
        };
        vec![Output::Event(HoldEvent::Acquired { token, certificate })]
    }

    /// Whether `reply` refuses with `behind` a version this candidate has
    /// reached: it answers a copy of a request sent before the candidate's
    /// version rose, and says nothing about the candidate's state now.
    fn answers_older_copy(&self, reply: &HoldReply) -> bool {
        matches!(
            reply,
            HoldReply::Refused {
                refusal: Refusal::Behind { version },
                ..
            } | HoldReply::PreVote {
                refusal: Some(Refusal::Behind { version }),
                ..
            } if *version <= self.version
        )
    }

    /// Whether a voter's reply means the round must end at once: the
    /// voter knows a state version newer than the candidate's own. Any
    /// other refusal counts against the round, and a holder stops only once
    /// a majority can no longer confirm: a newer token at one voter may be
    /// a rival's that never won.
    fn is_behind(&self, reply: &HoldReply) -> bool {
        matches!(
            reply,
            HoldReply::Refused {
                refusal: Refusal::Behind { version },
                ..
            } | HoldReply::PreVote {
                refusal: Some(Refusal::Behind { version }),
                ..
            } if *version > self.version
        )
    }

    /// Handles a message from another candidate.
    pub fn handle_peer(&mut self, from: WorkerId, msg: PeerMessage) -> Vec<Output> {
        match msg {
            PeerMessage::Back {
                rank,
                version,
                incarnation,
                token,
                claims,
            } => {
                if from == self.id {
                    return Vec::new();
                }
                self.highest = self.highest.max(token);
                let mine = self.release_token(token);
                match self.state {
                    State::Holding { .. }
                        if claims && rank < self.rank && version >= self.version =>
                    {
                        self.answers_back = true;
                        self.give_up(Some(Holder {
                            worker: from,
                            incarnation,
                        }))
                    }
                    State::Holding { .. } => Vec::new(),
                    // A voter names this member as holder while it does not
                    // hold, as when a take-over to it is late or lost. If it
                    // wants the hold it asks at once: those voters grant it,
                    // a late take-over finds it attempting and is taken, and
                    // an attempt it loses releases what the voters keep.
                    State::Idle { .. } if self.wish > Wish::Nothing => {
                        self.stray = self.stray.max(Some(mine));
                        self.start_attempt()
                    }
                    // Otherwise it releases up to the newest token the
                    // sender knows, which that voter takes over whatever
                    // older token it keeps for this member; now if idle,
                    // else once idle.
                    State::Idle { wait } if mine > Stamp::default() => {
                        self.start_release(mine, None, wait)
                    }
                    State::Idle { .. } => Vec::new(),
                    _ => {
                        self.stray = self.stray.max(Some(mine));
                        Vec::new()
                    }
                }
            }
            PeerMessage::TakeOver {
                token,
                certificate,
                version,
                back,
            } => {
                // An epoch newer than the one handed over supersedes it: the
                // votes for it were gathered while another holder was
                // granted the newer one. A successor behind the former
                // holder's state version must not act on it either, as no
                // voter would grant it the hold.
                let superseded = self.highest > token;
                let behind = self.version < version;
                let reading = matches!(self.state, State::PreVote { .. });
                self.highest = self.highest.max(token);
                if let Some(c) = certificate
                    && c.token == token
                    && c.holder == self.lifetime()
                    && self.let_go.is_none_or(|g| token > g)
                    && self.certified(&c)
                {
                    // An attempt that is reading the voters may have begun
                    // after a newer epoch was granted, which the handover
                    // does not show: it is taken once the read shows none.
                    if reading && !superseded && !behind {
                        if self.pending.as_ref().is_none_or(|(p, _)| *p < token) {
                            self.pending = Some((token, c));
                        }
                        return self.settle_pending().unwrap_or_default();
                    }
                    let takes = !superseded
                        && !behind
                        && match &self.state {
                            State::Idle { .. } => true,
                            State::Grant { token: t, .. } => *t == token,
                            // It releases an older epoch of its own: the
                            // voters that took that release keep only the
                            // older epoch, and take the newer one's confirm
                            // as its grant.
                            State::Releasing {
                                token: t,
                                successor: None,
                                ..
                            } => *t < token,
                            _ => false,
                        };
                    if takes {
                        return self.hold(token, c);
                    }
                    // Voters keep the epoch for this member, which cannot
                    // take it: it releases it, now if idle, else once idle.
                    self.stray = self.stray.max(Some(token));
                    return match self.state {
                        State::Idle { wait } => self.start_release(token, None, wait),
                        _ => Vec::new(),
                    };
                }
                if self.has_held(token) || (back && self.wish == Wish::Nothing) {
                    return Vec::new();
                }
                self.ask_now()
            }
        }
    }

    /// Starts an attempt at once, without the rank's wait, if idle.
    pub fn ask_now(&mut self) -> Vec<Output> {
        if self.is_idle() {
            self.start_attempt()
        } else {
            Vec::new()
        }
    }

    /// Whether this member has held the epoch `token` or a newer one. A
    /// take-over of such an epoch comes from a holder before that: it
    /// arrives late, and says nothing about what the member wants now.
    pub fn has_held(&self, token: Stamp) -> bool {
        self.held.is_some_and(|held| held >= token)
    }

    /// Takes in a token learned outside the voters' replies, with no
    /// certificate: the newest token a sink that cannot check certificates
    /// refused an effect for. A holder of an older token stops: it is
    /// superseded.
    pub fn observe(&mut self, token: Stamp) -> Vec<Output> {
        self.highest = self.highest.max(token);
        match self.state {
            State::Holding { token: held, .. } if token > held => {
                let then = self.after_failure();
                self.stop(held, StopReason::Superseded, then)
            }
            _ => Vec::new(),
        }
    }

    /// Takes in a certified token learned outside the voters' replies: a
    /// holder's announcement, or the newest certificate a sink refused an
    /// effect for. A certificate that does not show a quorum of this hold's
    /// voters is ignored; a holder of an older token stops.
    pub fn observe_certified(&mut self, certificate: &Certificate) -> Vec<Output> {
        if !self.certified(certificate) {
            return Vec::new();
        }
        self.observe(certificate.token)
    }

    /// Takes in that membership suspects this member, or declared it dead.
    /// A holder stops at once and asks again at once: it holds again only
    /// under a new grant, which the voters give it unless they declared it
    /// dead and granted another meanwhile.
    pub fn suspected(&mut self) -> Vec<Output> {
        match self.state {
            State::Holding { token, .. } => self.stop(token, StopReason::Suspected, 0),
            _ => Vec::new(),
        }
    }

    /// Starts a confirm round now, dropping one under way: once a majority
    /// answers that the token is still theirs, [`HoldEvent::Confirmed`]
    /// follows. Narrows, before an effect on a sink that cannot check
    /// tokens, the time in which a newer holder may exist unknown to this
    /// one; it cannot close it. Does nothing unless holding.
    pub fn confirm(&mut self) -> Vec<Output> {
        if self.holding().is_none() {
            return Vec::new();
        }
        self.start_confirm()
    }

    fn give_up(&mut self, successor: Option<Holder>) -> Vec<Output> {
        let State::Holding { token, .. } = self.state else {
            return Vec::new();
        };
        let reason = match successor {
            Some(successor) => StopReason::HandingOver { successor },
            None => StopReason::Released,
        };
        let mut out = vec![Output::Event(HoldEvent::Stopped { token, reason })];
        if successor.is_some() {
            self.handed = self.handed.max(Some(next_token(token)));
        }
        let then = self.after_failure();
        out.extend(self.start_release(token, successor, then));
        out
    }

    /// Stops acting and releases the hold, so the next candidate need not
    /// wait for anything. Does nothing unless holding.
    pub fn release(&mut self) -> Vec<Output> {
        self.give_up(None)
    }

    /// Stops acting and hands the hold to the lifetime `successor`: each
    /// voter that takes the handover grants the next epoch to it, and with
    /// the votes of a quorum this member sends the successor its
    /// certificate. Does nothing unless holding.
    pub fn hand_over(&mut self, successor: Holder) -> Vec<Output> {
        self.answers_back = false;
        self.give_up(Some(successor))
    }

    /// Takes in the voters whose lifetimes have ended, as membership
    /// declared. A release that the voters left can no longer bring to a
    /// quorum, counting those that took it, ends unfinished: the member is
    /// idle, and a voter that comes back with a grant of the token for it
    /// is cleared as for any member that holds nothing.
    pub fn voters_gone(&mut self, gone: &BTreeSet<WorkerId>) -> Vec<Output> {
        let quorum = self.config.quorum();
        let State::Releasing {
            round,
            successor: None,
            ..
        } = &self.state
        else {
            return Vec::new();
        };
        let able = self
            .config
            .voters
            .iter()
            .filter(|v| round.yes.contains(v) || !gone.contains(v))
            .count();
        if able >= quorum {
            return Vec::new();
        }
        self.release_failed()
    }

    /// Releases the token an idle member kept after an attempt that ended
    /// in a `back`, for a member that knows the holder will not hand it
    /// the hold: one that ranks before it. Does nothing unless idle with
    /// such a token.
    pub fn release_kept(&mut self) -> Vec<Output> {
        match (&self.state, self.stray) {
            (&State::Idle { wait }, Some(stray)) => self.start_release(stray, None, wait),
            _ => Vec::new(),
        }
    }

    /// Gives up an attempt under way, for a member that no longer wants
    /// the hold: after a grant was asked for, it releases the token, so
    /// that no voter keeps a grant of it and a late grant finds it used.
    /// The token it kept after a failed attempt, and a handover held back
    /// while it read the voters, are released too.
    /// Does nothing while holding or releasing.
    pub fn abandon(&mut self) -> Vec<Output> {
        if self.is_idle() {
            return self.release_kept();
        }
        if let Some((t, _)) = self.pending.take() {
            self.stray = self.stray.max(Some(t));
        }
        let then = self.after_failure();
        let token = match std::mem::replace(&mut self.state, State::Idle { wait: then }) {
            State::PreVote { .. } => None,
            State::Grant { token, .. } => Some(token),
            other => {
                self.state = other;
                return Vec::new();
            }
        };
        match token {
            Some(token) => {
                let last = self.release_token(token);
                self.start_release(last, None, then)
            }
            None => self.release_kept(),
        }
    }
}

// ---------------------------------------------------------------------------
// Sink fence
// ---------------------------------------------------------------------------

/// Why a [`SinkFence`] refused an effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SinkRefusal {
    /// The effect's token is older than the newest seen.
    Stale {
        /// The newest token seen.
        newest: Stamp,
    },
    /// An effect with this id was already taken.
    Duplicate,
}

/// The receiving side of a holder's effects: takes each effect id at most
/// once, and refuses effects whose token is older than the newest it has
/// seen, so a former holder that kept running cannot act through it.
///
/// A new holder first [raises](Self::raise) the fence of every sink it will
/// read or write, then reads: whatever it reads then comes after every
/// effect of an older epoch that the sink will ever take.
///
/// Effect ids should come from the request an effect answers, so that a new
/// holder redoing unanswered work produces the same ids. Taken ids are kept
/// for good: an id is taken once, whatever the epoch, and a newer holder
/// that redoes it is refused [`SinkRefusal::Duplicate`], which it takes
/// as done. A sink whose effects a newer epoch must be able to redo, with
/// the newest outcome kept, needs a ledger of each id's epoch and outcome
/// instead (`docs/protocol.md`, section 7.5).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SinkFence<K> {
    newest: Option<Stamp>,
    taken: BTreeSet<K>,
}

impl<K: Ord> Default for SinkFence<K> {
    fn default() -> Self {
        Self {
            newest: None,
            taken: BTreeSet::new(),
        }
    }
}

impl<K: Ord> SinkFence<K> {
    /// A fence that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The newest token seen.
    pub fn newest(&self) -> Option<Stamp> {
        self.newest
    }

    /// Number of effect ids taken.
    pub fn len(&self) -> usize {
        self.taken.len()
    }

    /// Whether no effect was taken.
    pub fn is_empty(&self) -> bool {
        self.taken.is_empty()
    }

    /// Raises the fence to `token` without taking an effect: from now on,
    /// effects under older tokens are refused. Refuses a token older than
    /// the newest seen; raising to the newest again changes nothing.
    pub fn raise(&mut self, token: Stamp) -> Result<(), SinkRefusal> {
        if let Some(newest) = self.newest
            && token < newest
        {
            return Err(SinkRefusal::Stale { newest });
        }
        self.newest = Some(token);
        Ok(())
    }

    /// Takes effect `id` under `token`, or refuses it. An accepted effect
    /// raises the newest token.
    pub fn accept(&mut self, token: Stamp, id: K) -> Result<(), SinkRefusal> {
        if let Some(newest) = self.newest
            && token < newest
        {
            return Err(SinkRefusal::Stale { newest });
        }
        if self.taken.contains(&id) {
            return Err(SinkRefusal::Duplicate);
        }
        self.taken.insert(id);
        self.newest = Some(token);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
