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
mod events;
mod keep;
mod mover;
mod moving;
mod named;
mod recovery;
mod signed;
mod sink;
mod tenures;
mod unreleased;
mod voter;
mod votes;
mod wait;

pub use events::{HoldEvent, Output, PeerMessage, StopReason, Verdict, Wish};
pub use mover::*;
pub use moving::*;
pub use recovery::*;
pub use signed::*;
pub use sink::{SinkFence, SinkRefusal};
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
    /// The voter promised a move of its voter set: it grants, confirms and
    /// releases nothing for this set any more ([`MoveDurable`]).
    Moving,
    /// The voter did not grant the token, and cannot tell whether a quorum
    /// did: the holder shows its certificate ([`OpenTenure`]).
    Unproven,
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

/// Whether a voter that refuses `request` as `recovering`, as it cannot
/// come to vote with the workers in reach now, keeps it all the same, and
/// decides it once it can vote: a release without a successor, for which
/// the candidate counts the voter as one that has not answered. No other
/// event tells the candidate that the voter recovered, and no link to it
/// closes. Any other request ends with that refusal.
pub fn answered_once_recovered(request: &HoldRequest) -> bool {
    matches!(
        request,
        HoldRequest::Release {
            successor: None,
            ..
        }
    )
}

/// Whether `new`, of the candidate whose `kept` request a voter keeps,
/// takes its place. One of a later round does, but a probe for the voter's
/// key takes the place of no request other than a probe. A probe waits
/// nowhere and counts toward nothing, while the round of a release or a
/// confirm kept here ends only with this voter's answer. The candidate asks
/// it once, and a probe of a later round, as a link to the voter opens,
/// must not drop it. The runtime's voter keeps requests so, and the move
/// model calls it too.
pub fn takes_the_place(kept: &HoldRequest, new: &HoldRequest) -> bool {
    let probe = |r: &HoldRequest| matches!(r, HoldRequest::PreVote { probe: true, .. });
    kept.round() <= new.round() && (probe(kept) || !probe(new))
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

// ---------------------------------------------------------------------------
// Candidate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Round {
    id: RoundId,
    yes: BTreeSet<WorkerId>,
    /// The newest answer that each voter gave to this pre-vote, as the
    /// voter's incarnation and the epoch the answer carried. What a voter
    /// keeps only grows within one incarnation, and a voter that lost its
    /// state answers from a newer one, so an answer older by that order
    /// left the voter before one heard already, and one of the same may
    /// have.
    heard_at: BTreeMap<WorkerId, (Incarnation, Stamp)>,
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
    /// The incarnation of each voter whose answer counts.
    lives: BTreeMap<WorkerId, Incarnation>,
    /// Voters whose answer a recovery ended: they are asked again, in the
    /// lifetime they run now. No other event would ask them.
    fenced: BTreeSet<WorkerId>,
    /// The voters that asked for the certificate: what is sent to them
    /// carries it.
    shown: BTreeSet<WorkerId>,
    /// Members that said in this round that no handover comes, each with
    /// the newest epoch it said so of. A `back` of that epoch or an older
    /// one would only bring the same word again, and goes to it no more,
    /// unless it claims the hold since.
    no_handover: BTreeMap<WorkerId, Stamp>,
}

impl Round {
    fn new(id: RoundId) -> Self {
        Self {
            id,
            yes: BTreeSet::new(),
            heard_at: BTreeMap::new(),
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
            lives: BTreeMap::new(),
            fenced: BTreeSet::new(),
            shown: BTreeSet::new(),
            no_handover: BTreeMap::new(),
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
        self.fenced.insert(voter);
        if let Some(key) = key {
            self.votes.retain(|v| v.seal.key != key);
        }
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
        /// The votes for the token so far, toward a certificate of the
        /// voters that the hold is on now, if `certificate` is of a set it
        /// moved on from.
        renewal: Vec<SignedVote>,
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
    /// The epoch that each voter counted out on a member's word keeps for
    /// it, as the word said. A `held` answer that names that member at a
    /// newer epoch says the voter keeps that epoch no more.
    unreleased_at: BTreeMap<WorkerId, Stamp>,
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
    /// Voters that refused that release as they promised a move of the
    /// voter set ([`Refusal::Moving`]): each keeps the epoch for this
    /// member, and is sent the release again once this candidate takes the
    /// move, if the set it moves to keeps it.
    frozen_releases: BTreeSet<WorkerId>,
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
    /// The moves that brought the hold to the voters of `config`, oldest
    /// first: a holder sends them with its certificate.
    moves: Vec<MoveCertificate>,
    /// The voters' lifetimes, and the recoveries that ended some.
    fencing: Fencing,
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
    /// The newest epoch handed to this member, until it holds that epoch or
    /// a newer one. It is handed by a take-over
    /// with a valid certificate, which a quorum voted for, or by a handover
    /// whose take-over has not come, which a voter tells by naming this
    /// member itself as holder. A voter may take that handover at any
    /// moment, also one where a pre-vote of this member is to stay, and
    /// keep it for this member above the epoch it is known to keep nothing
    /// at or below. A release of it therefore goes past no voter, and so
    /// does each later one, as a voter that took a release before it took
    /// the handover keeps the epoch all the same.
    given: Option<Stamp>,
    /// The last attempt failed for a reason that no event announces: the
    /// next one waits for the heartbeat, or for a voter to come back.
    stalled: bool,
    /// Voters that requests of the last attempt found no way to: out of
    /// reach until they come back or membership says anew who is.
    unreached: BTreeSet<WorkerId>,
    next_round: u64,
    state: State,
    /// A planted bug, for the test that finds it: a voter whose answer a
    /// recovery ended is asked nothing more.
    #[cfg(test)]
    asks_no_fenced: bool,
    /// A planted bug, for the test that finds it: a member that gives up
    /// withdraws nowhere, though a release with `waits` kept its place.
    #[cfg(test)]
    leaves_no_place: bool,
    /// A planted bug, for the test that finds it: a release sent again to
    /// a voter that is back says that its member waits, as when first
    /// sent, though the member wants the hold no more.
    #[cfg(test)]
    stale_waits: bool,
    /// A planted bug, for the test that finds it: a move keeps the voters
    /// where the member made way, which it waits for still.
    #[cfg(test)]
    keeps_ways_on_move: bool,
    /// A planted bug, for the test that finds it: a release that a voter
    /// refused as it promised a move does not go to it again.
    #[cfg(test)]
    leaves_frozen_releases: bool,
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
            unreleased_at: BTreeMap::new(),
            apart: BTreeSet::new(),
            told: BTreeMap::new(),
            claimers: BTreeSet::new(),
            last_release: None,
            lost_releases: BTreeSet::new(),
            frozen_releases: BTreeSet::new(),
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
            moves: Vec::new(),
            fencing: Fencing::default(),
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
            #[cfg(test)]
            asks_no_fenced: false,
            #[cfg(test)]
            leaves_no_place: false,
            #[cfg(test)]
            stale_waits: false,
            #[cfg(test)]
            keeps_ways_on_move: false,
            #[cfg(test)]
            leaves_frozen_releases: false,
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
    /// epoch it held, the tokens it let go, the voters' keys, the keys it
    /// evicted, the voters out of reach and the moves of its voter set.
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
        if earlier.moves.len() > self.moves.len() {
            self.moves.clone_from(&earlier.moves);
        }
    }

    /// Takes in that the next reply from voter `from` comes from its
    /// incarnation `incarnation`, and names the recoveries `recovered`
    /// that the voter recorded. A reply from a voter's lifetime that a
    /// known recovery ended counts for nothing, and one counted in the
    /// round under way is dropped: before it lost its state, the voter may
    /// have answered what it no longer knows of. The voter is asked again
    /// as the reply is handled ([`handle`](Self::handle)): nothing else
    /// would ask it, and the round may need it. Callers that never pass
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
    /// voters. It makes way at no voter of the old set: an idle member
    /// asks again there when it next may, as at the heartbeat. A voter that refused its last release as it
    /// promised the move, and that the new set keeps, is sent that release
    /// again. A holder keeps its epoch and confirms it there; its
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
        // It makes way nowhere now: each pre-vote it made way with waits on
        // the old set's word, which counts no more, and one that a voter
        // answered during the grant round under way told so in that round,
        // which starts again below. An idle member asks again on the new
        // set when it next may, as at the heartbeat: a caller that makes a
        // candidate and hands it its moves sends nothing it returns. It
        // keeps `stays`: each says what a voter stored of this member,
        // which a move changes nothing of, and a release that went past it
        // no more would void there the grant of the member that voter named.
        #[cfg(test)]
        let keeps = self.keeps_ways_on_move;
        #[cfg(not(test))]
        let keeps = false;
        if !keeps {
            self.made_way_at.clear();
        }
        // A voter that refused the last release as it promised this move
        // keeps the epoch: the release goes to it again, unless the move
        // retired it, whose copy nobody asks again.
        let frozen = std::mem::take(&mut self.frozen_releases);
        let mut out = Vec::new();
        if let Some((round, token)) = self.last_release
            && self.round_mut().is_none()
        {
            for v in frozen
                .into_iter()
                .filter(|v| self.config.voters.contains(v))
            {
                out.push(Output::Request(v, self.release_request(round, token)));
            }
        }
        // The round under way starts again on the new set, under a new
        // id: no answer from the old set counts there. A holder with no
        // confirm under way confirms its epoch there at once: no rhythm
        // asks it to later.
        if self.round_mut().is_none() && self.holding().is_some() {
            out.extend(self.start_confirm());
            return out;
        }
        let id = self.next_id();
        let Some(round) = self.round_mut() else {
            return out;
        };
        let before = std::mem::replace(round, Round::new(id)).id;
        // The last release is the release round, whatever id it runs
        // under: a voter that it finds no way to on the new set is sent it
        // again once it is back.
        if let Some((last, _)) = self.last_release.as_mut().filter(|(r, _)| *r == before) {
            *last = id;
        }
        out.extend(self.send_round());
        out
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

    /// Whether a round is under way: an attempt, a confirm or a release.
    fn in_round(&self) -> bool {
        matches!(
            self.state,
            State::PreVote { .. }
                | State::Grant { .. }
                | State::Releasing { .. }
                | State::Holding {
                    confirm: Some(_),
                    ..
                }
        )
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
            self.frozen_releases.clear();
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
            out.extend(self.backs(&round.held_by, Some(&round.no_handover)));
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
    /// in the successor's way. A member that gave up says nothing. Nor
    /// does one tell a member that said in the attempt under way that no
    /// handover comes of that epoch or a newer one.
    fn back_to(&self, held_by: &BTreeMap<WorkerId, Stamp>) -> Vec<Output> {
        let heard = match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => Some(&round.no_handover),
            _ => None,
        };
        self.backs(held_by, heard)
    }

    /// Tells each member in `held_by` but this one that this candidate is
    /// back, as [`back_to`](Self::back_to) does, past those that said in
    /// `heard` that no handover comes of the epoch told or a newer one.
    fn backs(
        &self,
        held_by: &BTreeMap<WorkerId, Stamp>,
        heard: Option<&BTreeMap<WorkerId, Stamp>>,
    ) -> Vec<Output> {
        if self.wish == Wish::Nothing {
            return Vec::new();
        }
        let told = |h: &WorkerId, kept: &Stamp| heard.and_then(|m| m.get(h)) >= Some(kept);
        let named = (held_by.iter()).filter(|&(h, kept)| *h != self.id && !told(h, kept));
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
        #[cfg(test)]
        if self.leaves_no_place {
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
    /// one, which a handover that failed names, and without `failed`. No
    /// voter voted to hand that epoch to the claimant, which releases what
    /// it kept for this member alone, and whose attempt goes on.
    fn no_handover(&self, claimant: WorkerId, claims: bool, token: Stamp) -> Vec<Output> {
        if !claims || claimant == self.id {
            return Vec::new();
        }
        let word = PeerMessage::TakeOver {
            token,
            certificate: None,
            version: self.version,
            back: true,
            failed: false,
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
                            failed: true,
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
    /// Not while a round is under way, an attempt, a confirm or a
    /// release: its own answers show the keys, and a pre-vote of a later
    /// round that reaches a voter before the round's request, as when both
    /// go again over a new link, would leave that request unkept. The
    /// candidate probes again once the round ends. The pre-vote says that
    /// it only asks for the key: it waits nowhere, as a voter would
    /// otherwise name a worker that may not want the hold, and needs no
    /// withdrawal.
    pub fn probe(&mut self) -> Vec<Output> {
        if self.in_round() {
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
        if self.stale(from, &signed.reply) {
            return Vec::new();
        }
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
        // A voter whose answer a recovery ended is asked again.
        let fenced = self.round_mut().map(|r| std::mem::take(&mut r.fenced));
        #[cfg(test)]
        let fenced = fenced.filter(|_| !self.asks_no_fenced);
        out.extend(self.ask(fenced.unwrap_or_default()));
        out
    }

    /// Whether `reply` answers the current pre-vote from an older
    /// incarnation of the voter, or from the same one with an older epoch,
    /// than an answer heard from that voter in the round. What a voter
    /// keeps only grows within one incarnation, and one that lost its state
    /// answers from a newer incarnation, from an older epoch or none. So
    /// such an answer left the voter before the one heard, and came late:
    /// it counts for nothing, whatever it says, and changes no record of
    /// the voter.
    fn stale(&self, from: WorkerId, reply: &HoldReply) -> bool {
        let HoldReply::PreVote {
            round: id, highest, ..
        } = reply
        else {
            return false;
        };
        let round = match &self.state {
            State::PreVote { round }
            | State::Grant { round, .. }
            | State::Releasing { round, .. }
            | State::Holding {
                confirm: Some(round),
                ..
            } => round,
            _ => return false,
        };
        let at = (self.fencing.current(from), *highest);
        round.id == *id && round.heard_at.get(&from).is_some_and(|b| at < *b)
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
        let life = self.fencing.current(from);
        if !self.fencing.counts(from, life) {
            return Vec::new();
        }
        // A vote counts in the incarnation it signs, which is the one it
        // came from: a proof against its voter needs both to be one.
        if matches!(signed.reply, HoldReply::Granted { .. }) && signed.incarnation != life {
            return Vec::new();
        }
        self.keys.insert(from, signed.key);
        let reply = signed.reply;
        self.heard_from(from, &reply);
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
            // The voter keeps the epoch of a release it refused so, until
            // the release reaches it on the set the move ends at. That may
            // be after a quorum took the release and the round ended: the
            // caller runs the move all the same, so that the candidate
            // takes it ([`moved`](Self::moved)).
            let release = self.last_release.is_some_and(|(r, _)| r == reply.round());
            #[cfg(test)]
            let release = release && !self.leaves_frozen_releases;
            if release {
                self.frozen_releases.insert(from);
            }
            return if current || release {
                vec![Output::Event(HoldEvent::Moving)]
            } else {
                Vec::new()
            };
        }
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
                    vec![Output::Request(from, self.shown_to(from, round, &request))]
                }
                _ => Vec::new(),
            };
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
        // grant for this member: it keeps the release, and answers it once
        // it recovered ([`answered_once_recovered`]); a link to it that
        // opens again sends it once more.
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
        // The newest answer heard from this voter in this round before.
        let before = round.heard_at.get(&from).copied();
        let heard = |highest| (life, highest);
        if let HoldReply::PreVote { highest, .. } = reply {
            let at = round.heard_at.entry(from).or_insert(heard(highest));
            *at = (*at).max(heard(highest));
        }
        // A voter that said yes to this pre-vote, and came to hold for
        // another member since, says so. Its yes counts no more, and the
        // answer is taken in as any `held` one. The pre-vote waits there,
        // and the holder named is told that this candidate is back. A
        // voter that came to hold for this candidate itself keeps its yes.
        let unnamed = waits
            && round.yes.contains(&from)
            && matches!(
                reply,
                HoldReply::PreVote {
                    refusal: Some(Refusal::Held { holder }),
                    ..
                } if holder != me
            );
        // One of the same epoch as the voter's newest answer before may
        // have left it before its yes, if the voter refused while another
        // member held and said yes once it was free. The voter then names
        // this member and answers it no more. It is asked once more, as
        // the voter answers what holds now, yes or `held`. An older one is
        // stale, and never comes this far.
        let ask_again = unnamed
            && matches!(reply, HoldReply::PreVote { highest, .. }
                if before == Some(heard(highest)));
        if unnamed {
            round.yes.remove(&from);
        }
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
        round.lives.insert(from, life);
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
        // Such a voter took the release before the handover, or missed
        // it, and the holder releases once more only when told again, also
        // after it said that no handover comes.
        let mut again = BTreeMap::new();
        for v in stale {
            let h = round.naming[&v];
            round.retold.insert(v);
            named.remove(&h);
            again.insert(h, round.held_by[&h]);
        }
        if pre_vote && (ok || waits) {
            self.open.insert(from);
        }
        // A voter names this member itself as holder, and so keeps that
        // epoch for it, by a handover whose take-over has not come. It may
        // be one where a pre-vote of this member is to stay, or one that
        // takes that handover later, so a release of the epoch goes past no
        // voter, as one handed over by a take-over (`given`).
        if let HoldReply::PreVote {
            refusal: Some(Refusal::Held { holder }),
            highest,
            ..
        } = reply
            && holder == me
        {
            self.given = self.given.max(Some(highest));
        }
        // A holder named for the first time, or with a newer epoch, hears
        // at once that this candidate is back: one that no longer holds
        // lets go.
        let mut out = self.back_to(&named);
        out.extend(self.backs(&again, None));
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
        if ask_again
            && let Some((round, request)) = self.request()
            && round.id == reply.round()
            && matches!(self.state, State::PreVote { .. })
        {
            out.push(Output::Request(from, request));
        }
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
            State::Holding { token, again, .. } => {
                let (token, again) = (*token, *again);
                if behind {
                    self.stop(token, StopReason::Behind)
                } else if yes >= quorum {
                    // A certificate with a vote of a voter that lied, or of a
                    // set the hold moved on from, is replaced as the votes
                    // come in (`renew`).
                    if let State::Holding {
                        unconfirmed,
                        confirm,
                        again,
                        ..
                    } = &mut self.state
                    {
                        (*unconfirmed, *confirm, *again) = (false, None, false);
                    }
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
                                        failed: false,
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
    fn hold(&mut self, token: Stamp, mut certificate: Certificate) -> Vec<Output> {
        if certificate.moves.is_empty() {
            certificate.moves.clone_from(&self.moves);
        }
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
            renewal: Vec::new(),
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
                // A member that claims the hold asks for it now, and what it
                // said of a handover before describes it no more.
                if claims
                    && let State::PreVote { round } | State::Grant { round, .. } = &mut self.state
                {
                    round.no_handover.remove(&from);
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
                    // Releasing, it holds nothing to hand over. A claimant
                    // that it hands the hold to now hears nothing, as the
                    // handover's own result, a take-over with or without a
                    // certificate, is the event it waits for.
                    _ => {
                        self.stray = self.stray.max(Some(mine));
                        let successor = Holder {
                            worker: from,
                            incarnation,
                        };
                        match self.state {
                            State::Releasing {
                                successor: Some(s), ..
                            } if s == successor => Vec::new(),
                            _ => self.no_handover(from, claims, token),
                        }
                    }
                }
            }
            PeerMessage::Unreleased { token, voter } => self.take_unreleased(from, token, voter),
            PeerMessage::TakeOver {
                token,
                certificate,
                version,
                back,
                failed,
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
                // A word that no handover comes changes nothing more. No
                // voter voted to hand the epoch to this member, and an
                // attempt under way waits at the voters that keep it for
                // the sender until the sender's release reaches them, the
                // event their refusals named. The round keeps the word, and
                // tells the sender of no epoch it let go again.
                if !failed {
                    if let State::PreVote { round } | State::Grant { round, .. } = &mut self.state {
                        let heard = round.no_handover.entry(from).or_default();
                        *heard = (*heard).max(token);
                    }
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

#[cfg(test)]
mod tests;
