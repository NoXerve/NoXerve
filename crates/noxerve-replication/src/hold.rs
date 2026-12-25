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
//!
//! A holder asks the voters for a reason only: its program asks, its own
//! lifetime was suspected ([`HoldCandidate::suspected`]), a voter that missed
//! the grant is back ([`HoldCandidate::voter_back`]), or too few voters are
//! in reach. A suspicion ends nothing by itself: the answers decide.
//!
//! A confirm round that cannot reach a quorum ends nothing either, however
//! long: the hold is **unconfirmed** ([`HoldEvent::Unconfirmed`]) until
//! voters are back. The holder stops on its own only if membership, too,
//! counts fewer voters than a quorum in reach
//! ([`HoldCandidate::voters_out_of_reach`]). That rule is local and serves
//! liveness: nobody who is cut off with a minority of the voters goes on as
//! the holder for good. No count of rounds decides any of it.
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
//! # Events, not time
//!
//! Nothing here counts time or rounds. A candidate asks when something
//! happened: the member wants the hold, a voter answers, a link closes,
//! membership says who is in reach, a voter comes back. A pre-vote that a
//! voter refuses because another member holds waits at that voter, which
//! answers it again once it can grant, to the best-ranked waiter first
//! (see `wait`). A candidate that reaches too few voters to win withdraws
//! its pre-votes, and asks again when reach changes. Only an attempt that
//! failed for a reason no event announces, such as a voter that recovers
//! its state, is asked again at membership's heartbeat
//! ([`HoldCandidate::heartbeat`]).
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

mod attempt;
mod keep;
mod named;
mod signed;
mod unreleased;
mod votes;
mod wait;

pub use signed::*;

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

/// The voters of one hold, what their signed statements are about, and
/// how many of them may fail.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HoldConfig {
    voters: Vec<WorkerId>,
    instance: Instance,
    scheme: Scheme,
    faults: Faults,
}

impl HoldConfig {
    /// A hold over `voters`, whose statements are signed with Ed25519 and
    /// who may crash.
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
        /// The candidate only asks for the voter's key: the pre-vote waits
        /// nowhere, and the voter names nobody by it.
        probe: bool,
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
        /// The sender makes way, and waits for the hold still: a voter
        /// that takes the release names it, so that the hold, free again,
        /// wakes no worse-ranked waiter. Never with a successor.
        waits: bool,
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
    /// The voter sees no path from the successor of a handover to itself:
    /// it took the release, and votes for no successor, so that it keeps
    /// no epoch for a member whose release could not reach it.
    NoPath,
    /// The voter names another member, which ranks before the one that
    /// asks, and which does not hold: it grants only that one while it
    /// names it. A pre-vote refused so waits, as one refused with `Held`,
    /// but the member named is told nothing, as it holds nothing to give
    /// up. A grant refused so makes the candidate make way: its pre-vote
    /// waits at the voter, and it asks again once the voter says more of
    /// it.
    Named {
        /// The member named.
        holder: WorkerId,
    },
    /// The voter takes the lifetime that asks for over, by membership's
    /// verdict on it. A pre-vote refused so waits nowhere: the candidate
    /// counts the voter out of the round, and its next pre-vote, once the
    /// verdict is taken back or from a new lifetime, gets an answer of its
    /// own.
    Dead,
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
    /// To a member that claimed the sender's hold, from a member that does
    /// not hold: "my release of `token` found no way to `voter`, which
    /// keeps it for me". The receiver counts that voter out of reach while
    /// it waits on voters that named the sender, until it hears from the
    /// voter again.
    Unreleased {
        /// The epoch released.
        token: Stamp,
        /// The voter that no way took the release to.
        voter: WorkerId,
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
    /// Too few voters are in reach for any confirm round to succeed.
    OutOfReach,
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
    /// This member still has the hold under `token`, as far as it knows,
    /// but too few voters can be asked now to confirm it: another may have
    /// a newer epoch. It is said once, until a confirm succeeds. For work
    /// that no fence protects, which may pause until
    /// [`Confirmed`](Self::Confirmed).
    Unconfirmed {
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
    /// Tell a voter that pre-votes of this candidate up to this round wait
    /// no more, and that it names this candidate no more.
    Withdraw(WorkerId, RoundId),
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VoterDurable {
    /// The newest token the voter has granted: its epoch counter.
    pub highest: Stamp,
    /// The member it granted `highest` to.
    pub holder: Option<Holder>,
    /// The holder released `highest`.
    pub released: bool,
    /// The newest state version the voter knows of.
    pub version: u64,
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
    /// For each member membership declared dead or gone, the newest of
    /// its lifetimes so declared: that one and every older one are over,
    /// and a newer one is alive until a verdict on it says otherwise.
    /// `None` if the voter knew no lifetime of the member at the verdict:
    /// then every lifetime is taken for over until an alive verdict.
    dead: BTreeMap<WorkerId, Option<Incarnation>>,
    /// The incarnation each member is known to run now.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
    /// The pre-votes that wait here until the voter can grant.
    waiting: wait::Waiting,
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
        self.durable
    }

    /// Takes in a state that was stored: the `store` of a [`Vote`], or of
    /// [`observe_version`](Self::observe_version), once it is on stable
    /// storage.
    pub fn stored(&mut self, durable: VoterDurable) {
        let before = std::mem::replace(&mut self.durable, durable);
        self.waiting.stored(durable, before);
    }

    /// The state to store if the voter learns of state version `version`
    /// on its own; `None` if it knows it already.
    pub fn observe_version(&self, version: u64) -> Option<VoterDurable> {
        (version > self.durable.version).then_some(VoterDurable {
            version,
            ..self.durable
        })
    }

    /// Takes in a verdict on `member` from a membership that names no
    /// lifetime: one on the lifetime the voter knows the member runs, by
    /// its link's handshake ([`lifetime`](Self::lifetime)), or else the
    /// newest it has heard of from it, as holder or as a pre-vote that waits
    /// here. That is a guess, right only where a member never starts again,
    /// as in models of one start per member: news of an old start's death
    /// that comes after the new start's handshake would end the new one.
    /// A caller whose membership knows which start a verdict is on, as the
    /// runtime's does, uses [`verdict_on`](Self::verdict_on), and takes no
    /// verdict that names no start.
    pub fn verdict(&mut self, member: WorkerId, verdict: Verdict) {
        let Some(incarnation) = self.known_lifetime(member) else {
            let holding = self.holding();
            match verdict {
                Verdict::Dead => {
                    self.dead.insert(member, None);
                }
                Verdict::Alive | Verdict::Suspect => {
                    self.dead.remove(&member);
                }
            }
            self.after_verdict(member, holding);
            return;
        };
        self.verdict_on(member, incarnation, verdict);
    }

    /// Takes in membership's verdict on lifetime `incarnation` of `member`.
    /// A dead one ends that lifetime and every older one, never a newer
    /// one: a member that comes back runs a new lifetime, alive until a
    /// verdict on it says otherwise. An alive one takes back a death of
    /// that same lifetime, declared by mistake, and makes it the lifetime
    /// the voter knows of the member, if it is newer.
    pub fn verdict_on(&mut self, member: WorkerId, incarnation: Incarnation, verdict: Verdict) {
        let holding = self.holding();
        match verdict {
            Verdict::Dead => {
                let newest = match self.dead.get(&member) {
                    Some(Some(d)) => incarnation.max(*d),
                    _ => incarnation,
                };
                self.dead.insert(member, Some(newest));
            }
            Verdict::Alive | Verdict::Suspect => {
                if self
                    .dead
                    .get(&member)
                    .is_some_and(|d| d.is_none_or(|d| d == incarnation))
                {
                    self.dead.remove(&member);
                }
                if self.lifetimes.get(&member).is_none_or(|&i| i < incarnation) {
                    self.lifetime(member, incarnation);
                }
            }
        }
        self.after_verdict(member, holding);
    }

    /// A verdict on `member` came, where the voter took `holding` to hold
    /// before it. A holder taken for dead by mistake holds again here: it
    /// comes to hold as by a grant, for the naming and the waiters.
    fn after_verdict(&mut self, member: WorkerId, holding: Option<Holder>) {
        if holding.is_none()
            && let Some(h) = self.holding()
            && h.worker == member
        {
            self.waiting.held_again(member, self.durable.highest);
        }
    }

    /// The lifetime of `member` that a verdict without one is about: the
    /// one its link's handshake showed, or else the newest the voter heard
    /// of from it.
    fn known_lifetime(&self, member: WorkerId) -> Option<Incarnation> {
        if let Some(&i) = self.lifetimes.get(&member) {
            return Some(i);
        }
        let held = (self.durable.holder)
            .filter(|h| h.worker == member)
            .map(|h| h.incarnation);
        held.into_iter().chain(self.waiting.rounds_of(member)).max()
    }

    /// Whether this voter takes lifetime `incarnation` of `member` for
    /// over by membership's verdict. A verdict on one lifetime says
    /// nothing of a newer one.
    pub fn takes_for_dead(&self, member: WorkerId, incarnation: Incarnation) -> bool {
        self.dead
            .get(&member)
            .is_some_and(|d| d.is_none_or(|d| incarnation <= d))
    }

    /// Takes in that `member` runs incarnation `incarnation` now, as its
    /// link's handshake shows: a holder of record with another incarnation
    /// is a lifetime that is over.
    pub fn lifetime(&mut self, member: WorkerId, incarnation: Incarnation) {
        self.lifetimes.insert(member, incarnation);
        self.waiting.forget_withdrawn(member, incarnation);
    }

    /// The member this voter granted the hold to, if it holds it still:
    /// not released, and its lifetime not over as far as the voter knows.
    pub fn holding(&self) -> Option<Holder> {
        let d = &self.durable;
        d.holder.filter(|&h| !d.released && !self.over(h))
    }

    /// Whether `holder`'s lifetime is over, as far as this voter knows.
    fn over(&self, holder: Holder) -> bool {
        self.takes_for_dead(holder.worker, holder.incarnation)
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
        Ok(())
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
    /// The decision on a grant of a token this voter has not granted: a
    /// voter that names a better-ranked member grants only that one, as a
    /// yes it gave before binds nobody, and the member it refuses makes
    /// way; otherwise [`grant`](Self::grant).
    fn grant_unless_named(
        &self,
        from: WorkerId,
        round: RoundId,
        token: Stamp,
        version: u64,
    ) -> Vote {
        if let Some(holder) = self.named_before(from)
            && self.check(from, version).is_ok()
        {
            return Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::Named { holder },
                    highest: self.durable.highest,
                },
                store: None,
            };
        }
        self.grant(from, round, token, version)
    }

    fn grant(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = self.durable;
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
                version: d.version.max(version),
            }),
        }
    }

    /// The decision on a grant or confirm of the token this voter granted
    /// to `from` already: yes, and the version raised, unless the holder's
    /// state is behind or it released the hold.
    fn again(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = self.durable;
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
                store: (version > d.version).then_some(VoterDurable { version, ..d }),
            },
        }
    }

    /// Decides on `request` from candidate `from`, as a voter that sees a
    /// path from every member. Changes nothing: the [`Vote`] says what to
    /// store before the reply leaves.
    pub fn vote(&self, from: WorkerId, request: &HoldRequest) -> Vote {
        self.vote_seeing(from, request, |_| true)
    }

    /// Decides on `request` from candidate `from`, where `reaches` says
    /// whether the voter sees a path from a member to itself, by the
    /// `via` records it has now: it votes for the successor of a handover
    /// only if it sees one. Changes nothing: the [`Vote`] says what to
    /// store before the reply leaves.
    pub fn vote_seeing(
        &self,
        from: WorkerId,
        request: &HoldRequest,
        reaches: impl Fn(WorkerId) -> bool,
    ) -> Vote {
        let d = self.durable;
        match *request {
            HoldRequest::PreVote { round, version, .. } => {
                // A voter that named a better-ranked member waits for it.
                let named = self
                    .named()
                    .filter(|&n| n != from && self.ranks_before(n, from));
                // A successor behind the state version handed over with the
                // hold hears that the voter keeps the epoch for it: it asks
                // for that epoch, is refused, and releases it.
                let handed = Holder {
                    worker: from,
                    incarnation: round.incarnation,
                };
                let kept = d.holder == Some(handed) && !d.released;
                // A lifetime taken for over waits nowhere: it hears so
                // first, and nothing of it is kept.
                let refusal = match self.check(from, version) {
                    _ if self.takes_for_dead(from, round.incarnation) => Some(Refusal::Dead),
                    Ok(()) => named.map(|holder| Refusal::Named { holder }),
                    Err(Refusal::Behind { .. }) if kept => Some(Refusal::Held { holder: from }),
                    Err(r) => Some(r),
                };
                Vote {
                    reply: HoldReply::PreVote {
                        round,
                        refusal,
                        highest: d.highest,
                    },
                    store: None,
                }
            }
            HoldRequest::Grant {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    // A copy of a grant already given.
                    self.again(from, round, token, version)
                } else {
                    self.grant_unless_named(from, round, token, version)
                }
            }
            HoldRequest::Confirm {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    self.again(from, round, token, version)
                } else if token > d.highest {
                    // A grant that a majority gave without this voter: the
                    // confirm asks for it, under the same checks as a grant
                    // that arrives late, the naming's included. One that
                    // comes after the member released that epoch here,
                    // over a link that closed, would hold it again.
                    self.grant_unless_named(from, round, token, version)
                } else {
                    Vote {
                        reply: HoldReply::Refused {
                            round,
                            refusal: Refusal::Superseded,
                            highest: d.highest,
                        },
                        store: None,
                    }
                }
            }
            HoldRequest::Release {
                round,
                token,
                successor,
                version,
                ..
            } => {
                let seen = successor.is_none_or(|s| reaches(s.worker));
                self.release(from, round, token, successor, version, seen)
            }
        }
    }

    /// The decision on a release of `token` by `from`, which hands the hold
    /// to `successor` if it names one.
    ///
    /// A handover grants the next epoch to the successor at once, unless
    /// its lifetime is over: then the voter only takes the release. A
    /// voter that knows a newer state version than the holder's refuses
    /// the handover, as it would refuse that version a grant, and keeps the
    /// hold as it is: the holder then releases it instead. A voter that
    /// sees no path from the successor (`seen` false) takes the release
    /// and refuses the handover with [`Refusal::NoPath`]: an epoch it kept
    /// for that successor, the successor's release might never reach, and
    /// with too few votes the holder releases plainly. A token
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
        seen: bool,
    ) -> Vote {
        let d = self.durable;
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
        let mine = self.of_record(from, round, token)
            || (token > d.highest && self.check(from, u64::MAX).is_ok());
        if !mine {
            return Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::Superseded,
                    highest: d.highest,
                },
                store: None,
            };
        }
        if successor.is_some() && version < d.version {
            return Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::Behind { version: d.version },
                    highest: d.highest,
                },
                store: None,
            };
        }
        // A voter that names a member ranking before the sender refused it
        // a grant of an epoch newer than it knows: it keeps nothing for the
        // sender, and the release changes nothing there. Stored, it would
        // void a grant of the same epoch to the member named, which chose
        // its epoch from what the same voters said.
        if successor.is_none() && token > d.highest && self.named_before(from).is_some() {
            return Vote {
                reply: HoldReply::Released { round },
                store: None,
            };
        }
        let successor = successor.filter(|&s| !self.over(s));
        let released = VoterDurable {
            highest: token,
            holder: Some(Holder {
                worker: from,
                incarnation: round.incarnation,
            }),
            released: true,
            version: d.version,
        };
        match successor {
            Some(_) if !seen => Vote {
                reply: HoldReply::Refused {
                    round,
                    refusal: Refusal::NoPath,
                    highest: token,
                },
                store: (released != d).then_some(released),
            },
            Some(s) => Vote {
                reply: HoldReply::Granted {
                    round,
                    token: next,
                    holder: s,
                },
                // The successor holds under the state version handed over
                // with the hold, or not at all.
                store: Some(VoterDurable {
                    highest: next,
                    holder: Some(s),
                    released: false,
                    version: d.version.max(version),
                }),
            },
            None => Vote {
                reply: HoldReply::Released { round },
                store: (released != d).then_some(released),
            },
        }
    }

    /// Decides on `request`, keeps a pre-vote that waits, stores at once
    /// and returns the reply: for callers whose storage cannot fail, such
    /// as simulations. A late answer that the store made due is for
    /// [`due`](Self::due).
    pub fn handle(&mut self, from: WorkerId, request: &HoldRequest) -> HoldReply {
        self.handle_on(from, 0, request, |_| true)
    }

    /// [`handle`](Self::handle), for a request that came on `from`'s link
    /// `link`, to a voter that sees a path from a member only where
    /// `reaches` says so ([`vote_seeing`](Self::vote_seeing)).
    pub fn handle_on(
        &mut self,
        from: WorkerId,
        link: u64,
        request: &HoldRequest,
        reaches: impl Fn(WorkerId) -> bool,
    ) -> HoldReply {
        let vote = self.vote_seeing(from, request, reaches);
        self.take_pre_vote(from, link, request, &vote.reply);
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
    yes: BTreeSet<WorkerId>,
    /// Voters at which a pre-vote of this round waits: they refused it
    /// because another member holds, and answer again once they can grant.
    waits: BTreeSet<WorkerId>,
    no: BTreeSet<WorkerId>,
    /// Voters that a request of this round did not reach.
    lost: BTreeSet<WorkerId>,
    /// Members that voters named as holders, told once more in this round
    /// that this candidate is back, on their own claim.
    told_again: BTreeSet<WorkerId>,
    /// Voters that came back before they answered this round: a request
    /// that did not reach one may have gone before it was back, and it is
    /// asked once more, once for each time it is back.
    backed: BTreeSet<WorkerId>,
    /// Members that voters named as holders in refusals, each with the
    /// newest epoch a voter that named it keeps for it.
    held_by: BTreeMap<WorkerId, Stamp>,
    /// The holder each voter names as its last word in this round.
    naming: BTreeMap<WorkerId, WorkerId>,
    /// The member that each voter where this round's pre-vote waits
    /// names in its place: the voter's order puts that member first.
    named_at: BTreeMap<WorkerId, WorkerId>,
    /// The holder that each voter's last answer in this round named, of
    /// any kind: what counts a voter out on membership's word.
    word: BTreeMap<WorkerId, WorkerId>,
    /// Voters that named this candidate itself as holder: a handover to it
    /// whose take-over has not come.
    mine: BTreeSet<WorkerId>,
    /// Members that a voter waiting in this round named as holder, and then
    /// no more: each with the newest epoch told to it, which it let go at
    /// that voter.
    let_go: BTreeMap<WorkerId, Stamp>,
    /// Voters on whose word a member was told again that this candidate is
    /// back, as they keep an epoch that it let go elsewhere.
    retold: BTreeSet<WorkerId>,
    /// Voters that answered a pre-vote of an earlier round again during
    /// this one: their word changed since, and the pre-vote was withdrawn.
    spoke: BTreeSet<WorkerId>,
    /// The votes among the yes answers, for a certificate.
    votes: Vec<SignedVote>,
}

impl Round {
    fn new(id: RoundId) -> Self {
        Self {
            id,
            yes: BTreeSet::new(),
            waits: BTreeSet::new(),
            no: BTreeSet::new(),
            lost: BTreeSet::new(),
            backed: BTreeSet::new(),
            told_again: BTreeSet::new(),
            held_by: BTreeMap::new(),
            naming: BTreeMap::new(),
            named_at: BTreeMap::new(),
            word: BTreeMap::new(),
            mine: BTreeSet::new(),
            let_go: BTreeMap::new(),
            retold: BTreeSet::new(),
            spoke: BTreeSet::new(),
            votes: Vec::new(),
        }
    }

    fn answered(&self, voter: WorkerId) -> bool {
        self.yes.contains(&voter) || self.no.contains(&voter)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum State {
    /// Not holding, and not asking: see [`HoldCandidate::resume`].
    Idle,
    /// Asking whether a majority would grant.
    PreVote { round: Round },
    /// Asking a majority to grant `token`.
    Grant { round: Round, token: Stamp },
    /// Holding `token` under `certificate`; whether the program was told
    /// that the hold is unconfirmed; a confirm round, if one is under way,
    /// and whether another has to follow it.
    Holding {
        token: Stamp,
        certificate: Certificate,
        unconfirmed: bool,
        confirm: Option<Round>,
        again: bool,
    },
    /// Releasing `token`, or handing it over to `successor`.
    Releasing {
        round: Round,
        token: Stamp,
        successor: Option<Holder>,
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
    /// The members whose handover the token in `stray` is kept for: those
    /// it claimed the hold of when its attempt failed.
    kept_for: BTreeSet<WorkerId>,
    /// Members that no way took a `back` with `claims` to: a claim of
    /// their hold counts as not made, until they are heard of again.
    lost_backs: BTreeSet<WorkerId>,
    /// Voters that keep an epoch for a member whose release found no way
    /// to them, by that member: out of reach of the attempts that wait on
    /// them, until this candidate hears from them again.
    unreleased: BTreeMap<WorkerId, WorkerId>,
    /// Members that membership has in its view and out of this one's
    /// reach: no claim of their hold reaches them, so the voters that name
    /// them count out of reach of the attempt under way.
    apart: BTreeSet<WorkerId>,
    /// Members that told this one, by a `back` with `claims`, that voters
    /// name it as holder, each with the newest epoch it said a voter keeps
    /// for this one: the first release of that epoch takes them as its
    /// claimers.
    told: BTreeMap<WorkerId, Stamp>,
    /// The members that claimed the epoch of the last release without a
    /// successor, or a voter keeps no newer one for this member by their
    /// word: they hear if that release finds no way to a voter. Each
    /// `back` with `claims` so makes at most one release's claimers, and
    /// what they hear grows with the voters, not with every release.
    claimers: BTreeSet<WorkerId>,
    /// The round and the epoch of its last release without a successor.
    last_release: Option<(RoundId, Stamp)>,
    /// Voters that the request of that release found no way to after a
    /// quorum took it: each is sent it again once it is back.
    lost_releases: BTreeSet<WorkerId>,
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
    /// The round of the last probe for voters' keys.
    probed: Option<RoundId>,
    /// The handover under way answers a `back`.
    answers_back: bool,
    /// While holding: the members whose `back` claimed the hold while they
    /// ranked after this one, with their rank, state version and
    /// incarnation.
    claims: BTreeMap<WorkerId, (u32, u64, Incarnation)>,
    /// The newest epoch it handed to a successor: the successor's, never
    /// this member's to release.
    handed: Option<Stamp>,
    /// The voters' keys, as their signed answers showed them.
    keys: BTreeMap<WorkerId, VoterKey>,
    /// Keys whose owners a proof shows to have lied: their answers count
    /// for nothing.
    evicted: BTreeSet<VoterKey>,
    /// The voters out of reach, as membership last said.
    gone: BTreeSet<WorkerId>,
    /// The voters at which a pre-vote of the attempt under way, or of the
    /// last one, may wait or name this member: those it withdraws from.
    open: BTreeSet<WorkerId>,
    /// Whether it released with `waits` since its last attempt began: the
    /// voters that took that release name it, until its next pre-vote
    /// comes, or it withdraws there as it wants the hold no more.
    kept_place: bool,
    /// Voters that refused a grant of this member naming a better-ranked
    /// member: its pre-vote waits at each, and it asks again only once
    /// one of them says more of it.
    made_way_at: BTreeSet<WorkerId>,
    /// The voters where a pre-vote of this member is to stay after its
    /// attempt ended, those where it made way and those counted out for
    /// a member that cannot release, each with the newest epoch that the
    /// voter is known to keep nothing of this member at or below: it
    /// named another member, or kept another's epoch, while it refused
    /// this one. Every release goes past such a voter if its epoch is no
    /// newer, as a release ends each older attempt of its member there;
    /// a newer one, which the voter may keep, goes to it, and the pre-vote
    /// there ends ([`release_past_stays`](Self::release_past_stays)).
    stays: BTreeMap<WorkerId, Stamp>,
    /// The newest epoch handed to this member by a take-over with a valid
    /// certificate, which a quorum voted for, until it
    /// holds that epoch or a newer one, or a release of it goes out: a
    /// voter may take that handover at any moment, also one where a
    /// pre-vote of this member is to stay, and keep it for this member
    /// above the epoch it is known to keep nothing at or below. A release
    /// of it therefore goes past no voter.
    given: Option<Stamp>,
    /// The last attempt failed for a reason that no event announces: the
    /// next one waits for the heartbeat, or for a voter to come back.
    stalled: bool,
    /// Voters that requests of the last attempt found no way to: out of
    /// reach until they come back or membership says anew who is.
    unreached: BTreeSet<WorkerId>,
    next_round: u64,
    state: State,
}

impl HoldCandidate {
    /// A candidate on worker `id`, in its lifetime `incarnation`, with
    /// succession rank `rank` (0 is the most preferred). It is idle until
    /// [`resume`](Self::resume).
    pub fn new(id: WorkerId, incarnation: Incarnation, config: HoldConfig, rank: u32) -> Self {
        Self {
            id,
            config,
            rank,
            incarnation,
            version: 0,
            highest: Stamp::default(),
            last: None,
            stray: None,
            kept_for: BTreeSet::new(),
            lost_backs: BTreeSet::new(),
            unreleased: BTreeMap::new(),
            apart: BTreeSet::new(),
            told: BTreeMap::new(),
            claimers: BTreeSet::new(),
            last_release: None,
            lost_releases: BTreeSet::new(),
            wish: Wish::Hold,
            pending: None,
            held: None,
            let_go: None,
            probed: None,
            answers_back: false,
            claims: BTreeMap::new(),
            handed: None,
            keys: BTreeMap::new(),
            evicted: BTreeSet::new(),
            gone: BTreeSet::new(),
            open: BTreeSet::new(),
            kept_place: false,
            made_way_at: BTreeSet::new(),
            stays: BTreeMap::new(),
            given: None,
            stalled: false,
            unreached: BTreeSet::new(),
            next_round: 0,
            state: State::Idle,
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

    /// The candidate's succession rank, which it tells holders in a `back`.
    /// Voters rank waiting candidates by the same order themselves.
    pub fn rank(&self) -> u32 {
        self.rank
    }

    /// Takes a new succession rank, when the view changed: a holder that
    /// took the hold while it ranked first in a smaller view hands it to
    /// the best-ranked member whose `back` claimed it, once it ranks below
    /// that one. A waiting candidate whose rank changed tells each member
    /// named in its attempt that it now ranks before its new rank
    /// ([`Self::tell_rank`]).
    pub fn set_rank(&mut self, rank: u32) -> Vec<Output> {
        self.rank = rank;
        self.make_way()
    }

    /// A holder hands the hold to the best-ranked member whose `back`
    /// claimed it, if that one ranks before it.
    fn make_way(&mut self) -> Vec<Output> {
        let best = self.claims.iter().min_by_key(|(_, c)| c.0);
        match best {
            Some((&worker, &(r, version, incarnation)))
                if self.holding().is_some() && r < self.rank && version >= self.version =>
            {
                self.answers_back = true;
                self.give_up(Some(Holder {
                    worker,
                    incarnation,
                }))
            }
            _ => Vec::new(),
        }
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
        self.gone.clone_from(&earlier.gone);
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
        matches!(self.state, State::Idle)
    }

    /// Whether an attempt (a pre-vote or grant round) is under way.
    pub fn is_attempting(&self) -> bool {
        matches!(self.state, State::PreVote { .. } | State::Grant { .. })
    }

    /// The pre-vote round under way and the voters at which the candidate
    /// believes its pre-vote of that round waits: each refused it because
    /// another member holds, and answers it again once it can grant.
    pub fn waits_at(&self) -> Option<(RoundId, &BTreeSet<WorkerId>)> {
        match &self.state {
            State::PreVote { round } => Some((round.id, &round.waits)),
            _ => None,
        }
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

    fn to_all(&self, request: HoldRequest) -> Vec<Output> {
        self.config
            .voters
            .iter()
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    fn request(&self) -> Option<(&Round, HoldRequest)> {
        let version = self.version;
        Some(match &self.state {
            State::Idle | State::Holding { confirm: None, .. } => return None,
            State::PreVote { round } => (
                round,
                HoldRequest::PreVote {
                    round: round.id,
                    version,
                    probe: false,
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
                    waits: self.waits(*successor),
                },
            ),
        })
    }

    /// Whether a release with `successor` says that this member makes way
    /// and waits for the hold still: none is named, and its program wants
    /// the hold until it has it.
    fn waits(&self, successor: Option<Holder>) -> bool {
        successor.is_none() && self.wish == Wish::Hold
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

    /// Sends the current round's request to every voter.
    fn send_round(&self) -> Vec<Output> {
        self.request()
            .map(|(_, r)| self.to_all(r))
            .unwrap_or_default()
    }

    fn start_attempt(&mut self) -> Vec<Output> {
        let round = self.new_round();
        self.state = State::PreVote { round };
        self.stalled = false;
        self.made_way_at.clear();
        self.stays.clear();
        // Its pre-vote takes the place of each naming its release kept.
        self.kept_place = false;
        self.send_round()
    }

    fn start_confirm(&mut self) -> Vec<Output> {
        let round = self.new_round();
        if let State::Holding { confirm, again, .. } = &mut self.state {
            *confirm = Some(round);
            *again = false;
        }
        self.send_round()
    }

    /// Releases `token` to every voter, or hands it over to `successor` if
    /// given.
    fn start_release(&mut self, token: Stamp, successor: Option<Holder>) -> Vec<Output> {
        if self.stray.is_some_and(|s| token >= s) {
            self.stray = None;
            self.kept_for.clear();
        }
        self.let_go = self.let_go.max(Some(token));
        self.kept_place |= self.waits(successor);
        let round = self.new_round();
        if successor.is_none() {
            self.last_release = Some((round.id, token));
            self.lost_releases.clear();
            let (covered, newer): (BTreeMap<_, _>, _) = std::mem::take(&mut self.told)
                .into_iter()
                .partition(|&(_, claimed)| claimed <= token);
            self.told = newer;
            self.claimers = covered.into_keys().collect();
        }
        self.state = State::Releasing {
            round,
            token,
            successor,
        };
        let mut out = self.send_round();
        if successor.is_none() {
            self.release_past_stays(token, &mut out);
        }
        out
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
        if round.yes.len() + round.no.len() + round.waits.len() <= most_no {
            return None;
        }
        let (t, c) = self.pending.take()?;
        // A take-over of an epoch it held or let go since is over.
        let over = self.has_held(t) || self.let_go.is_some_and(|g| t <= g);
        if self.highest <= t && !over {
            return Some(self.hold(t, c));
        }
        self.stray = self.stray.max(Some(t));
        None
    }

    /// A failed attempt: it withdraws what may still wait of it, tells the
    /// holders that voters named that this candidate is back if it did not
    /// yet, and releases what a grant round may have left at voters.
    /// `stalled` says that no event will announce a reason to try again.
    fn fail_attempt(&mut self, stalled: bool) -> Vec<Output> {
        if let Some((t, _)) = self.pending.take() {
            self.stray = self.stray.max(Some(t));
        }
        let state = std::mem::replace(&mut self.state, State::Idle);
        let (round, token) = match state {
            State::PreVote { round } => (round, None),
            State::Grant { round, token } => (round, Some(token)),
            other => {
                self.state = other;
                return Vec::new();
            }
        };
        self.stalled = stalled;
        // A voter that answered this round is in reach, whatever request
        // of it did not reach the voter before.
        let answered = |v: &&WorkerId| round.answered(**v) || round.waits.contains(*v);
        self.unreached = round
            .lost
            .iter()
            .filter(|v| !answered(v))
            .copied()
            .collect();
        let mut out = self.withdraw_at(round.id);
        // A pre-vote told each holder named when it first was; a grant
        // round that voters refused tells them now.
        if token.is_some() {
            out.extend(self.back_to(&round.held_by));
        }
        // A claim is a `back` to another holder that a way took; an epoch
        // that voters keep for this member itself is released.
        let me = self.id;
        let claims = self.wish == Wish::Hold;
        let claimed: BTreeSet<WorkerId> = (round.held_by.keys())
            .filter(|&&h| claims && h != me && !self.lost_backs.contains(&h))
            .copied()
            .collect();
        let yields = self.claims.values().any(|&(rank, ..)| rank < self.rank);
        match (token, self.stray) {
            // A holder that takes the claim hands over the epoch after its
            // own, which is the one asked for here as a rule: released now,
            // it would void the handover at every voter it reaches. It is
            // kept instead, and released when an attempt fails again or the
            // member no longer wants the hold; a take-over of it, or of a
            // newer epoch, makes it this member's own. One kept before is
            // released now, with this one.
            // A `back` that named this very epoch counts as nothing kept
            // before, and so does an older epoch that a `back` named alone,
            // which a voter may keep for this member or for another one it
            // names: the release of the epoch kept now covers it. A
            // better-ranked member that claimed the hold has it next: the
            // epoch is released for it, as a holder hands over.
            (Some(token), stray)
                if !claimed.is_empty()
                    && !yields
                    && stray
                        .is_none_or(|s| s == token || (s < token && self.kept_for.is_empty())) =>
            {
                self.stray = Some(self.release_token(token));
                self.kept_for = claimed;
            }
            (Some(token), _) => {
                let last = self.release_token(token);
                out.extend(self.start_release(last, None));
            }
            (None, Some(stray)) => {
                out.extend(self.start_release(stray, None));
            }
            _ => {}
        }
        if self.is_idle() {
            out.extend(self.resume());
        }
        out
    }

    /// Tells each member in `held_by` but this one, which voters named as
    /// holder, that this candidate is back, with the epoch those voters
    /// keep for it: if it does not hold, it releases that epoch, and never
    /// a newer one that a voter which missed a handover would take from it
    /// in the successor's way. A member that gave up says nothing.
    fn back_to(&self, held_by: &BTreeMap<WorkerId, Stamp>) -> Vec<Output> {
        if self.wish == Wish::Nothing {
            return Vec::new();
        }
        let named = held_by.iter().filter(|&(&h, _)| h != self.id);
        named
            .map(|(&h, &kept)| {
                let back = PeerMessage::Back {
                    rank: self.rank,
                    version: self.version,
                    incarnation: self.incarnation,
                    token: kept,
                    claims: self.wish == Wish::Hold,
                };
                Output::Peer(h, back)
            })
            .collect()
    }

    /// The candidate is idle again after a release round: if a voter may
    /// still keep a token for it, that token is released; otherwise it
    /// asks again if it wants the hold.
    fn released(&mut self) -> Vec<Output> {
        // A voter that the release found no way to during the round keeps
        // the epoch for this member: it is sent the release again once it
        // is back, as one lost after the round ended. Nobody else may ever
        // tell it, as no waiter there hears of a holder it named.
        if let State::Releasing {
            round,
            successor: None,
            ..
        } = &self.state
            && self.last_release.is_some_and(|(r, _)| r == round.id)
        {
            let lost = round.lost.iter().filter(|v| !round.answered(**v));
            self.lost_releases.extend(lost.copied().collect::<Vec<_>>());
        }
        self.state = State::Idle;
        match self.stray {
            Some(stray) => self.start_release(stray, None),
            None if self.wish != Wish::Hold => self.leave_place(),
            None => self.resume(),
        }
    }

    /// Withdraws at every voter, as of its newest round, if a release with
    /// `waits` may have left a voter naming this member, which wants the
    /// hold no more: that naming would otherwise stand until its link
    /// closes, and keep every worse-ranked waiter there waiting.
    fn leave_place(&mut self) -> Vec<Output> {
        if !std::mem::take(&mut self.kept_place) {
            return Vec::new();
        }
        let newest = RoundId {
            incarnation: self.incarnation,
            seq: self.next_round,
        };
        self.config
            .voters
            .iter()
            .map(|&v| Output::Withdraw(v, newest))
            .collect()
    }

    /// Stops holding `token` for `reason`, and releases it.
    fn stop(&mut self, token: Stamp, reason: StopReason) -> Vec<Output> {
        let mut out = vec![Output::Event(HoldEvent::Stopped { token, reason })];
        out.extend(self.tell_claimants(token));
        let last = self.release_token(token);
        out.extend(self.start_release(last, None));
        out
    }

    /// This member lets go of `token`, or of an attempt, without a
    /// successor: each member whose claim it kept ([`claims`](Self::claims))
    /// is told, by a take-over of `token` without a certificate, that no
    /// handover comes to it. Such a member may keep the next epoch at
    /// voters for the handover it waits for: told nothing, it would keep
    /// it for good, and wait at voters that name members that wait on it.
    /// Told, it releases that epoch and asks anew. A handover tells them
    /// nothing: the voters that vote for it answer the pre-votes waiting
    /// there, naming the successor, which the claimants claim from next.
    fn tell_claimants(&mut self, token: Stamp) -> Vec<Output> {
        let claimants = std::mem::take(&mut self.claims).into_keys();
        claimants
            .flat_map(|w| self.no_handover(w, true, token))
            .collect()
    }

    /// Tells `claimant`, if it `claims` the hold, that no handover comes
    /// from this member: a take-over without a certificate of `token`,
    /// the epoch it let go or that voters keep for it, and not of the next
    /// one, which a handover that failed names. No voter voted to hand
    /// that epoch to the claimant: it releases what it kept for this
    /// member alone, and an attempt of it goes on.
    fn no_handover(&self, claimant: WorkerId, claims: bool, token: Stamp) -> Vec<Output> {
        if !claims || claimant == self.id {
            return Vec::new();
        }
        let word = PeerMessage::TakeOver {
            token,
            certificate: None,
            version: self.version,
            back: true,
        };
        vec![Output::Peer(claimant, word)]
    }

    /// A release or handover round that no quorum took. A release is left
    /// as it is: a voter that still names this member hears of it again
    /// from the next contender's `back`. A handover that no quorum took
    /// becomes a release, and the successor is told to ask.
    fn release_failed(&mut self) -> Vec<Output> {
        let State::Releasing {
            token, successor, ..
        } = self.state
        else {
            return Vec::new();
        };
        match successor {
            None => self.released(),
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
                out.extend(self.start_release(token, None));
                out
            }
        }
    }

    /// Asks every voter whose key this candidate does not know yet for a
    /// pre-vote, in a round of its own: the signed answers show the keys
    /// ([`voter_keys`](Self::voter_keys)), and count toward nothing else.
    /// Not while an attempt is under way: its own answers show the keys,
    /// and a pre-vote of another round would take the place of the
    /// attempt's at a voter where it waits. The pre-vote says that it
    /// only asks for the key: it waits nowhere, as a voter would otherwise
    /// name a worker that may not want the hold, and needs no withdrawal.
    pub fn probe(&mut self) -> Vec<Output> {
        if self.is_attempting() {
            return Vec::new();
        }
        let round = self.next_id();
        self.probed = Some(round);
        let request = HoldRequest::PreVote {
            round,
            version: self.version,
            probe: true,
        };
        let voters = self.config.voters.iter();
        let unknown = voters.filter(|v| !self.keys.contains_key(v));
        unknown
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    /// Handles a signed reply from voter `from`. Replies from non-voters,
    /// signed by a key that is not the sender's, that do not verify, from
    /// an evicted key, to other rounds, or repeated, are ignored.
    pub fn handle(&mut self, from: WorkerId, signed: SignedReply) -> Vec<Output> {
        let marked = self.unreleased.len();
        let reply = signed.reply;
        let mut out = self.take_reply(from, signed);
        // A voter counts in reach again: an attempt that stalled for want
        // of it asks anew.
        if self.unreleased.len() < marked {
            out.extend(self.counted_in_again());
        }
        self.take_word(from, &reply);
        out.extend(self.make_way_for_unreleased());
        out
    }

    fn take_reply(&mut self, from: WorkerId, signed: SignedReply) -> Vec<Output> {
        let c = &self.config;
        if c.voters.binary_search(&from).is_err()
            || self.evicted.contains(&signed.key)
            || c.scheme.owner(&signed.key) != from
            || !signed.verify(self.id, &c.instance, c.scheme)
        {
            return Vec::new();
        }
        self.keys.insert(from, signed.key);
        let reply = signed.reply;
        self.heard_from(from, &reply);
        self.note_named(from, &reply);
        if let Some(out) = self.woken(from, &reply) {
            return out;
        }
        if let HoldReply::PreVote { highest, .. } | HoldReply::Refused { highest, .. } = reply {
            self.highest = self.highest.max(highest);
        }
        if self.answers_older_copy(&reply) {
            // The voter's version is one this candidate has reached: the
            // refusal answers an older copy of the request, sent before the
            // version rose. The voter stays unanswered, and is asked again
            // under the current version, which it does not refuse as
            // behind unless its own rose too.
            return match self.request() {
                Some((round, request)) if round.id == reply.round() && !round.answered(from) => {
                    vec![Output::Request(from, request)]
                }
                _ => Vec::new(),
            };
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
        // A pre-vote refused because another member holds, or because the
        // voter names a better-ranked one, waits at the voter, for a member
        // that wants the hold until it has it.
        let pre_vote = matches!(reply, HoldReply::PreVote { .. });
        let waits = self.wish == Wish::Hold
            && matches!(
                reply,
                HoldReply::PreVote {
                    refusal: Some(Refusal::Held { .. } | Refusal::Named { .. }),
                    ..
                }
            );
        if self.round_mut().map(|r| r.id) != Some(reply.round()) {
            // A pre-vote of a round that is over, which may wait at the
            // voter or name this member there: it is withdrawn. A probe's
            // waits nowhere.
            let open = matches!(
                reply,
                HoldReply::PreVote {
                    refusal: None | Some(Refusal::Held { .. } | Refusal::Named { .. }),
                    ..
                }
            ) && self.probed != Some(reply.round());
            // One that a stalled attempt left waiting at a voter it counts
            // out stays, to wake it once the voter can grant.
            let stays =
                self.stalled && self.unreleased.contains_key(&from) && self.open.contains(&from);
            if let (true, State::Grant { round, .. }) = (open && !stays, &mut self.state) {
                round.spoke.insert(from);
            }
            return match open && !stays {
                true => vec![Output::Withdraw(from, reply.round())],
                false => Vec::new(),
            };
        }
        let me = self.id;
        // A voter names in this one's place a member that claimed the
        // epoch this one keeps: it makes way for it now, as on its claim
        // ([`handle_peer`](Self::handle_peer)).
        let gives_way = matches!(self.state, State::PreVote { .. })
            && self.stray.is_some()
            && matches!(reply, HoldReply::PreVote {
                refusal: Some(Refusal::Named { holder }), ..
            } if self.claims.contains_key(&holder));
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        if round.answered(from) || unanswered {
            return Vec::new();
        }
        if let HoldReply::PreVote {
            refusal: Some(Refusal::Named { holder }),
            ..
        } = reply
        {
            round.named_at.insert(from, holder);
            if gives_way {
                return self.fail_attempt(false);
            }
        }
        let mut named = BTreeMap::new();
        let was = (pre_vote && round.waits.contains(&from))
            .then(|| round.naming.get(&from).copied())
            .flatten();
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
            // A holder is told again when a voter keeps a newer epoch for
            // it than any told before in this round: it took a handover
            // meanwhile, and lets go of nothing older.
            if pre_vote && round.held_by.get(&holder).is_none_or(|&k| highest > k) {
                named.insert(holder, highest);
            }
            if holder == me && pre_vote {
                round.mine.insert(from);
            }
            let kept = round.held_by.entry(holder).or_default();
            *kept = (*kept).max(highest);
            round.naming.insert(from, holder);
        } else if pre_vote {
            round.naming.remove(&from);
        }
        if ok {
            round.waits.remove(&from);
            round.yes.insert(from);
            if let Some(vote) = signed.vote() {
                round.votes.push(vote);
            }
        } else if waits {
            round.waits.insert(from);
        } else {
            round.no.insert(from);
        }
        // A waiting voter that named a holder and now does not saw it let
        // go of the epoch told to it. A voter that names it at that epoch
        // still missed the release, or took a handover of that epoch after
        // the release came: it gives nobody the hold until it hears the
        // release again, so the holder is told again, once for each such
        // voter in this round.
        if let Some(gone) = was.filter(|&h| round.naming.get(&from) != Some(&h))
            && let Some(&kept) = round.held_by.get(&gone)
        {
            let seen = round.let_go.entry(gone).or_default();
            *seen = (*seen).max(kept);
        }
        let stale: Vec<WorkerId> = (round.naming.iter())
            .filter(|&(v, h)| {
                round.waits.contains(v)
                    && !round.retold.contains(v)
                    && round.let_go.get(h) >= round.held_by.get(h)
            })
            .map(|(&v, _)| v)
            .collect();
        for v in stale {
            let h = round.naming[&v];
            round.retold.insert(v);
            named.entry(h).or_insert(round.held_by[&h]);
        }
        if pre_vote && (ok || waits) {
            self.open.insert(from);
        }
        // A holder named for the first time, or with a newer epoch, hears
        // at once that this candidate is back: one that no longer holds
        // lets go.
        let mut out = self.back_to(&named);
        out.extend(match reply {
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
        });
        out.extend(self.tally(behind));
        out
    }

    /// Goes on from the answers that the round under way has so far, the
    /// last of which was `behind` or not.
    fn tally(&mut self, behind: bool) -> Vec<Output> {
        let quorum = self.config.quorum();
        let me = self.lifetime();
        let able = self.able();
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        let yes = round.yes.len();
        let mine = round.mine.len();
        let kept = round.held_by.get(&me.worker).copied();
        let votes = round.votes.clone();
        match &self.state {
            // A voter knows a newer state version: a grant under this one
            // would be stopped at the first confirm, so the attempt ends
            // until the candidate's version catches up.
            State::PreVote { .. } | State::Grant { .. } if behind => self.fail_attempt(true),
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
                // Only an epoch that it never held nor let go: voters that
                // missed its release keep such an epoch for it too.
                let fresh =
                    kept.filter(|&t| !self.has_held(t) && self.let_go.is_none_or(|g| t > g));
                if let Some(token) = kept.filter(|_| fresh.is_none()) {
                    // A voter keeps for this candidate an epoch that it held
                    // or let go already: the voter missed the release, or
                    // took a handover of that epoch after the release came.
                    // It keeps the epoch until it hears the release again,
                    // and gives nobody else the hold meanwhile: the attempt
                    // ends, releases it once more, and asks anew.
                    self.stray = self.stray.max(Some(token));
                    return self.fail_attempt(false);
                }
                if mine > 0
                    && mine + yes >= quorum
                    && let Some(token) = fresh
                {
                    // Voters keep an epoch for this candidate, handed to it
                    // by a take-over that has not come, and with those that
                    // said yes they are a quorum: it asks for that epoch.
                    // Those that keep it vote for it again; the others grant
                    // it, or refuse and end the attempt.
                    self.last = Some(token);
                    let round = self.new_round();
                    self.state = State::Grant { round, token };
                    return self.send_round();
                }
                if yes >= quorum {
                    let floor = self.last_token(self.highest).max(self.highest);
                    let token = next_token(floor);
                    self.last = Some(token);
                    let round = self.new_round();
                    self.state = State::Grant { round, token };
                    self.send_round()
                } else if self.reach() < quorum {
                    // Too few voters in reach: it withdraws, and asks again
                    // when reach changes.
                    self.fail_attempt(false)
                } else if able < quorum {
                    // Refused by too many: it asks again at the heartbeat.
                    self.fail_attempt(true)
                } else {
                    Vec::new()
                }
            }
            State::Grant { token, .. } => {
                let token = *token;
                if yes >= quorum {
                    let certificate = Certificate::from_votes(token, me, votes);
                    self.hold(token, certificate)
                } else if able < quorum || self.reach() < quorum {
                    // Another member got the epoch first: it asks again at
                    // once, and its pre-vote waits; or a voter names a
                    // better-ranked member, and it makes way.
                    self.fail_grant()
                } else {
                    Vec::new()
                }
            }
            State::Holding {
                token,
                certificate,
                again,
                ..
            } => {
                let (token, mut certificate, again) = (*token, certificate.clone(), *again);
                if behind {
                    self.stop(token, StopReason::Behind)
                } else if yes >= quorum {
                    if self.has_vote_of_a_liar(&certificate) {
                        certificate = Certificate::from_votes(token, me, votes);
                    }
                    self.state = State::Holding {
                        token,
                        certificate,
                        unconfirmed: false,
                        confirm: None,
                        again: false,
                    };
                    let mut out = vec![Output::Event(HoldEvent::Confirmed { token })];
                    if again {
                        out.extend(self.start_confirm());
                    }
                    out
                } else {
                    self.weigh()
                }
            }
            State::Releasing {
                token, successor, ..
            } => {
                let (token, successor) = (*token, *successor);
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
                    out.extend(self.released());
                    out
                } else if able < quorum {
                    self.release_failed()
                } else {
                    Vec::new()
                }
            }
            State::Idle => Vec::new(),
        }
    }

    /// Holds `token` under `certificate` from now on.
    fn hold(&mut self, token: Stamp, certificate: Certificate) -> Vec<Output> {
        self.stray = self.stray.filter(|&s| s > token);
        self.pending = self.pending.take().filter(|(t, _)| *t > token);
        self.last = self.last.max(Some(token));
        self.highest = self.highest.max(token);
        self.held = self.held.max(Some(token));
        // What waits of its attempt at voters that did not grant it is
        // withdrawn: they would name it once it lets go.
        let mut out = Vec::new();
        if let Some(round) = self.round_mut().map(|r| (r.id, r.yes.clone())) {
            let (id, granted) = round;
            let granted = matches!(self.state, State::Grant { .. }).then_some(granted);
            self.open
                .retain(|v| granted.as_ref().is_none_or(|g| !g.contains(v)));
            out = self.withdraw_at(id);
        }
        // A voter that refused it `named` binds nothing once it holds, and
        // what its attempts knew of the voters where its pre-vote was to
        // stay is over: such a voter may keep this epoch now, by the
        // handover it voted for or a confirm it took as the grant it
        // missed, and every release of it reaches every voter.
        self.given = self.given.filter(|&g| g > token);
        self.stays.clear();
        self.made_way_at.clear();
        self.state = State::Holding {
            token,
            certificate: certificate.clone(),
            unconfirmed: false,
            confirm: None,
            again: false,
        };
        out.insert(0, Output::Event(HoldEvent::Acquired { token, certificate }));
        // A better-ranked member that claimed the hold during the attempt
        // has it next.
        out.extend(self.make_way());
        out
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
                if claims {
                    match self.last_release {
                        Some((_, released)) if token <= released => {
                            self.claimers.insert(from);
                        }
                        _ => {
                            let claimed = self.told.entry(from).or_insert(token);
                            *claimed = (*claimed).max(token);
                        }
                    }
                }
                self.highest = self.highest.max(token);
                let mine = self.release_token(token);
                // A member that this one keeps an epoch for, for its
                // handover, claims the hold itself: it holds nothing to
                // hand over, whatever the ranks in either view.
                let kept_for_nothing = claims
                    && self.stray.is_some()
                    && self.kept_for.remove(&from)
                    && self.kept_for.is_empty();
                match self.state {
                    // The epoch kept for it is released, as when no way
                    // took the claim to it, and the voters that keep it
                    // grant whom their order puts first.
                    State::Idle | State::PreVote { .. } if kept_for_nothing => {
                        self.claims.insert(from, (rank, version, incarnation));
                        match self.state {
                            State::Idle => self.release_kept(),
                            _ => self.fail_attempt(false),
                        }
                    }
                    State::Holding { .. }
                        if claims && rank < self.rank && version >= self.version =>
                    {
                        self.answers_back = true;
                        self.give_up(Some(Holder {
                            worker: from,
                            incarnation,
                        }))
                    }
                    State::Holding { .. } => {
                        if claims {
                            self.claims.insert(from, (rank, version, incarnation));
                        }
                        Vec::new()
                    }
                    // A voter names this member to a better-ranked one that
                    // claims the hold, while this one does not hold: it
                    // makes way as a holder would, and releases that epoch
                    // before it asks again, else the better one waits on
                    // that voter and this one on the voters that name the
                    // better one.
                    State::Idle
                        if self.wish > Wish::Nothing
                            && claims
                            && rank < self.rank
                            && mine > Stamp::default() =>
                    {
                        self.claims.insert(from, (rank, version, incarnation));
                        self.stray = self.stray.max(Some(mine));
                        self.start_release(mine, None)
                    }
                    // A voter names this member as holder while it does not
                    // hold, as when a take-over to it is late or lost. If it
                    // wants the hold it asks at once: those voters grant it,
                    // a late take-over finds it attempting and is taken, and
                    // an attempt it loses releases what the voters keep.
                    State::Idle if self.wish > Wish::Nothing => {
                        if claims {
                            self.claims.insert(from, (rank, version, incarnation));
                        }
                        self.stray = self.stray.max(Some(mine));
                        self.start_attempt()
                    }
                    // Otherwise it releases up to the newest token the
                    // sender knows, which that voter takes over whatever
                    // older token it keeps for this member; now if idle,
                    // else once idle. A claim it does not keep is answered:
                    // no handover comes to the sender.
                    State::Idle => {
                        let mut out = self.no_handover(from, claims, token);
                        if mine > Stamp::default() {
                            out.extend(self.start_release(mine, None));
                        }
                        out
                    }
                    // A voter keeps an epoch for this member, which asks
                    // for the hold, and names it to a better-ranked member
                    // that claims it: this one makes way as a holder would.
                    // It ends its attempt and releases that epoch, so that
                    // the voter can name the better one, and asks again.
                    // A claimant that a voter where this attempt waits
                    // names in its place counts as better-ranked, whatever
                    // the ranks in this member's view: the voters' order
                    // puts it first, and they grant it first.
                    // An epoch it held and let go already counts too: a
                    // voter that was down missed the release, and keeps
                    // the epoch until it hears it again.
                    State::PreVote { ref round }
                        if claims
                            && (rank < self.rank
                                || round.named_at.values().any(|&n| n == from))
                            && mine > Stamp::default() =>
                    {
                        self.stray = self.stray.max(Some(mine));
                        self.fail_attempt(false)
                    }
                    // A voter names this member to another as holder of an
                    // epoch that it held or let go already: the voter missed
                    // the release, or took a handover of that epoch after
                    // the release came. Whatever the rank of the one that
                    // tells, the voter gives nobody the hold until it hears
                    // the release again: the attempt ends, releases it once
                    // more, and asks anew.
                    State::PreVote { .. }
                        if token > Stamp::default()
                            && (self.has_held(token)
                                || self.let_go.is_some_and(|g| token <= g)) =>
                    {
                        if claims {
                            self.claims.insert(from, (rank, version, incarnation));
                        }
                        self.stray = self.stray.max(Some(mine));
                        self.fail_attempt(false)
                    }
                    // A member that claims the hold while this one asks for
                    // it has it next, once this one holds. If voters named
                    // it to this one as holder, and it ranks after this
                    // one, it is told once more in this round that this one
                    // is back: it may have taken an epoch at those voters
                    // since it was first told, and it makes way.
                    State::PreVote { .. } | State::Grant { .. } => {
                        if claims {
                            self.claims.insert(from, (rank, version, incarnation));
                        }
                        self.stray = self.stray.max(Some(mine));
                        match claims && rank > self.rank {
                            true => self.tell_again(from),
                            false => Vec::new(),
                        }
                    }
                    // Releasing, it holds nothing to hand over.
                    _ => {
                        self.stray = self.stray.max(Some(mine));
                        self.no_handover(from, claims, token)
                    }
                }
            }
            PeerMessage::Unreleased { voter, .. } => self.take_unreleased(from, voter),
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
                // An epoch it knows, below any it asked for itself.
                let known = token <= self.highest && self.stray.is_none_or(|s| token < s);
                let behind = self.version < version;
                let reading = matches!(self.state, State::PreVote { .. });
                self.highest = self.highest.max(token);
                // A late take-over of an epoch it held, or older, is no
                // news: each release of what it held reached every voter.
                let certified = certificate
                    .filter(|c| c.token == token && c.holder == self.lifetime())
                    .filter(|c| !self.has_held(token) && self.certified(c));
                // Voters voted to hand this epoch to this member: one may
                // keep it for it anywhere, also when the member let go of
                // that epoch, as one it asked for itself. A take-over
                // without a certificate hands nothing, as a member that
                // tells that no handover comes sends its own epoch.
                if let Some(c) = certified {
                    self.given = self.given.max(Some(token));
                    // An epoch it let go of already, as one it asked for
                    // itself, it cannot take: it releases it again.
                    let fresh = self.let_go.is_none_or(|g| token > g);
                    // An attempt that is reading the voters may have begun
                    // after a newer epoch was granted, which the handover
                    // does not show: it is taken once the read shows none.
                    if fresh && reading && !superseded && !behind {
                        if self.pending.as_ref().is_none_or(|(p, _)| *p < token) {
                            self.pending = Some((token, c));
                        }
                        return self.settle_pending().unwrap_or_default();
                    }
                    let takes = fresh
                        && !superseded
                        && !behind
                        && match &self.state {
                            State::Idle => true,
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
                    // A pre-vote that waits would keep it for good: that
                    // attempt ends, and asks again after the release, at
                    // the next heartbeat if it is behind.
                    self.stray = self.stray.max(Some(token));
                    return match self.state {
                        State::Idle => self.start_release(token, None),
                        State::PreVote { .. } => self.fail_attempt(behind),
                        _ => Vec::new(),
                    };
                }
                if self.has_held(token) || (back && self.wish == Wish::Nothing) {
                    return Vec::new();
                }
                // No handover comes from `from`: an epoch kept for its
                // handover alone is released, and an attempt that heard
                // voters keep that epoch, or a newer one, for `from` goes
                // on, as no voter voted to hand it to this member.
                let kept_for_nothing = back
                    && self.stray.is_some()
                    && self.kept_for.remove(&from)
                    && self.kept_for.is_empty();
                if kept_for_nothing {
                    return match self.state {
                        State::Idle => self.release_kept(),
                        State::PreVote { .. } => self.fail_attempt(false),
                        _ => Vec::new(),
                    };
                }
                // Of an epoch it knows already, it is a word that no
                // handover comes, not a handover that failed, which names
                // the epoch after the sender's: no voter voted to hand it
                // to this member, and nothing else changes.
                if back && known {
                    return Vec::new();
                }
                // A voter that took the handover no longer answers the
                // pre-vote under way: it asks anew.
                if let State::PreVote { round } = &self.state {
                    let round = round.id;
                    self.state = State::Idle;
                    let mut out = self.withdraw_at(round);
                    out.extend(self.start_attempt());
                    return out;
                }
                self.ask_now()
            }
        }
    }

    /// Starts an attempt at once if idle, whatever the member wants: a
    /// `try`, or a take-over that did not gather a quorum.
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
                self.stop(held, StopReason::Superseded)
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

    fn give_up(&mut self, successor: Option<Holder>) -> Vec<Output> {
        let State::Holding { token, .. } = self.state else {
            return Vec::new();
        };
        let reason = match successor {
            Some(successor) => StopReason::HandingOver { successor },
            None => StopReason::Released,
        };
        let mut out = vec![Output::Event(HoldEvent::Stopped { token, reason })];
        match successor {
            None => out.extend(self.tell_claimants(token)),
            Some(_) => self.claims.clear(),
        }
        if successor.is_some() {
            self.handed = self.handed.max(Some(next_token(token)));
        }
        out.extend(self.start_release(token, successor));
        out
    }

    /// Stops acting and releases the hold, so the next candidate need not
    /// wait for anything, and wants it no more until told otherwise
    /// ([`set_wish`](Self::set_wish)). Does nothing unless holding.
    pub fn release(&mut self) -> Vec<Output> {
        if self.holding().is_some() {
            // It lets the hold go: it does not ask for it again.
            self.wish = Wish::Nothing;
        }
        self.give_up(None)
    }

    /// Stops acting and hands the hold to the lifetime `successor`: each
    /// voter that takes the handover grants the next epoch to it, and with
    /// the votes of a quorum this member sends the successor its
    /// certificate. It wants the hold no more until told otherwise. Does
    /// nothing unless holding.
    pub fn hand_over(&mut self, successor: Holder) -> Vec<Output> {
        if self.holding().is_some() {
            // It gives the hold away: it does not ask for it back.
            self.wish = Wish::Nothing;
        }
        self.answers_back = false;
        self.give_up(Some(successor))
    }

    /// Releases the token an idle member kept after an attempt that ended
    /// in a `back`, for a member that knows the holder will not hand it
    /// the hold: one that ranks before it. Does nothing unless idle with
    /// such a token. The voters where its pre-vote is to stay are left out
    /// as every release leaves them out ([`release_past_stays`](Self::release_past_stays)).
    pub fn release_kept(&mut self) -> Vec<Output> {
        match (&self.state, self.stray) {
            (State::Idle, Some(stray)) => self.start_release(stray, None),
            _ => Vec::new(),
        }
    }

    /// Gives up an attempt under way, for a member that no longer wants
    /// the hold: after a grant was asked for, it releases the token, so
    /// that no voter keeps a grant of it and a late grant finds it used.
    /// The token it kept after a failed attempt, and a handover held back
    /// while it read the voters, are released too. The claims that it
    /// heard while it asked go, each claimant told that no handover comes
    /// ([`tell_claimants`](Self::tell_claimants)), as it may keep an epoch
    /// for one: one that still wants the hold claims again once this
    /// member holds, as by a handover, which it then owes no member that
    /// has given up since. Does nothing else while holding or releasing.
    pub fn abandon(&mut self) -> Vec<Output> {
        let mut told = Vec::new();
        if self.holding().is_none() {
            told = self.tell_claimants(self.stray.unwrap_or(self.highest));
        }
        if self.is_idle() {
            let mut out = told;
            out.extend(self.leave_place());
            out.extend(self.release_kept());
            return out;
        }
        if let Some((t, _)) = self.pending.take() {
            self.stray = self.stray.max(Some(t));
        }
        let (round, token) = match std::mem::replace(&mut self.state, State::Idle) {
            State::PreVote { round } => (round.id, None),
            State::Grant { round, token } => (round.id, Some(token)),
            other => {
                self.state = other;
                return told;
            }
        };
        let mut out = told;
        out.extend(self.withdraw_at(round));
        out.extend(match token {
            Some(token) => {
                let last = self.release_token(token);
                self.start_release(last, None)
            }
            None => self.release_kept(),
        });
        out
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
