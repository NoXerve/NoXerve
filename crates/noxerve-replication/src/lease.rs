//! State kind `lease`: a lease fenced by epoch, held by a majority of a
//! fixed set of voters. No clock decides anything.
//!
//! Three state machines take part. A [`LeaseVoter`] runs on each voter and
//! decides whom it grants the lease to. A [`LeaseCandidate`] runs on every
//! member that may hold the lease; it asks for the lease, confirms it while
//! it holds it, and releases or hands it over. A [`SinkFence`] runs wherever
//! the holder's effects land.
//!
//! # Authority is the epoch
//!
//! A grant carries a fencing token, a [`Stamp`] `(epoch, 0)`: the **epoch**.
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
//! A voter that granted the lease to a holder grants it to nobody else while
//! the holder keeps it: until the holder releases it or hands it over, or
//! the voter's membership declares the holder's lifetime dead ([`Verdict`],
//! [`LeaseVoter::lifetime`]). Only then can a candidate win a newer epoch,
//! and the holder learns it is behind and stops:
//!
//! - a confirm round ([`LeaseCandidate::confirm`]) that a majority cannot
//!   answer with the holder's own epoch;
//! - a newer epoch from elsewhere ([`LeaseCandidate::observe`]): the new
//!   holder's announcement, or a sink's refusal;
//! - a suspicion of its own lifetime ([`LeaseCandidate::suspected`]); it
//!   holds again only under a new grant.
//!
//! A holder also stops after [`LeaseConfig::stop_after`] of its own rounds
//! without a successful confirm. That rule is local and serves liveness
//! only: a holder cut off from the voters stops acting on its own.
//!
//! # Rounds, not time
//!
//! A candidate's only notion of time is its own **round**: the caller calls
//! [`LeaseCandidate::tick`] at whatever pace it likes, and every wait is a
//! count of ticks: the rank's wait before an attempt, the wait after a
//! failed one, resends, and the holder's confirm rounds. Voters have no
//! timers at all. Rounds pace one member's own loop; no message carries
//! them, and no member compares them with another's.
//!
//! # Durable state
//!
//! A voter's [`VoterDurable`] must survive restarts. [`LeaseVoter::vote`]
//! decides without changing the voter, and returns the state to store with
//! the reply; the caller stores it, then hands it to
//! [`LeaseVoter::stored`], and only then sends the reply. A voter whose
//! write fails keeps its old state and sends nothing. A voter that restarts
//! with its stored state goes on at once: it promised nothing for a time. A
//! voter without durable state answers every request with
//! [`Refusal::Recovering`] ([`recovering`]).

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::{ClusterSalt, View, WorkerId, place};

use crate::{Error, Incarnation, Stamp};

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

/// The voters of one lease, and the counts of rounds a candidate waits.
/// Every count is in the candidate's own rounds ([`LeaseCandidate::tick`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseConfig {
    voters: Vec<WorkerId>,
    step: u64,
    retry: u64,
    resend: u64,
    attempt: u64,
    confirm_every: u64,
    stop_after: u64,
}

impl LeaseConfig {
    /// A lease over `voters`. Defaults: a rank waits 2 rounds per place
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
            step: 2,
            retry: 4,
            resend: 2,
            attempt: 10,
            confirm_every: 5,
            stop_after: 20,
        })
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
            return Err(Error::LeaseRounds {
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

    /// Votes needed: a majority of the voters.
    pub fn quorum(&self) -> usize {
        self.voters.len() / 2 + 1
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

/// The ranking of `view`'s members as holders of the lease `name`, best
/// first: a member's rank is its position. Every member computes the same
/// order.
pub fn succession(salt: &ClusterSalt, view: &View, name: &[u8]) -> Vec<WorkerId> {
    place(salt, view, b"noxerve lease", name, view.members().len())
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
pub enum LeaseRequest {
    /// "Would you grant me the lease now?" Changes nothing on the voter.
    PreVote {
        /// Matches the reply.
        round: RoundId,
        /// The candidate's state version.
        version: u64,
    },
    /// "Grant me the lease under this token."
    Grant {
        /// Matches the reply.
        round: RoundId,
        /// The new fencing token.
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
    /// "I have stopped; drop my lease", and with a successor, "reserve it
    /// for that member".
    Release {
        /// Matches the reply.
        round: RoundId,
        /// The token released.
        token: Stamp,
        /// The member the lease is handed to, if any.
        successor: Option<WorkerId>,
    },
}

impl LeaseRequest {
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
    /// Another member holds the lease, and its lifetime is not over.
    Held {
        /// That holder.
        holder: WorkerId,
    },
    /// The lease is reserved for another member.
    Reserved {
        /// That member.
        successor: WorkerId,
    },
    /// The token is not newer than the newest the voter has granted.
    Stale,
    /// The token of a confirm or release is no longer the voter's newest,
    /// or belongs to another member.
    Superseded,
}

/// A voter's reply. Provisional: the wire format is defined by the protocol
/// specification.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LeaseReply {
    /// The answer to a pre-vote.
    PreVote {
        /// Matches the request.
        round: RoundId,
        /// Why the voter would not grant now; `None` if it would.
        refusal: Option<Refusal>,
        /// The newest token the voter has granted.
        highest: Stamp,
    },
    /// The grant was given, or the confirm answered: the token is the
    /// voter's newest, granted to the candidate.
    Granted {
        /// Matches the request.
        round: RoundId,
        /// The token.
        token: Stamp,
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

impl LeaseReply {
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
pub fn recovering(request: &LeaseRequest) -> LeaseReply {
    match *request {
        LeaseRequest::PreVote { round, .. } => LeaseReply::PreVote {
            round,
            refusal: Some(Refusal::Recovering),
            highest: Stamp::default(),
        },
        _ => LeaseReply::Refused {
            round: request.round(),
            refusal: Refusal::Recovering,
            highest: Stamp::default(),
        },
    }
}

/// A message between candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeerMessage {
    /// From a candidate to a member that a voter named as holder: "I am
    /// back, at this rank and state version". A holder yields if the sender
    /// ranks earlier and is not behind; a member that does not hold the
    /// lease releases whatever token a voter may still keep for it.
    Back {
        /// The sender's rank.
        rank: u32,
        /// The sender's state version.
        version: u64,
    },
    /// To a successor, from the former holder once a majority reserved the
    /// lease for it, or from a candidate that a reservation for it held up:
    /// "ask now".
    TakeOver {
        /// The newest token the sender knows.
        token: Stamp,
    },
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
    /// No confirm round succeeded in [`LeaseConfig::stop_after`] rounds.
    Unconfirmed,
    /// It released the lease.
    Released,
    /// It is handing the lease over to `successor`.
    HandingOver {
        /// The member the lease goes to.
        successor: WorkerId,
    },
}

/// Something the caller should know about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LeaseEvent {
    /// This member holds the lease under `token` and may act from now on,
    /// sending the token with every effect.
    Acquired {
        /// The fencing token: the epoch.
        token: Stamp,
    },
    /// A majority of the voters answered that `token` is still their newest
    /// and this member's.
    Confirmed {
        /// The fencing token.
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
    /// lease for this member.
    Released {
        /// The token released.
        token: Stamp,
    },
    /// A majority reserved the lease for the successor.
    HandedOver {
        /// The token that was held.
        token: Stamp,
        /// The successor.
        successor: WorkerId,
    },
}

/// What a candidate asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Send a request to a voter.
    Request(WorkerId, LeaseRequest),
    /// Send a message to another candidate.
    Peer(WorkerId, PeerMessage),
    /// Report an event.
    Event(LeaseEvent),
}

// ---------------------------------------------------------------------------
// Voter
// ---------------------------------------------------------------------------

/// A holder of record: a member and the incarnation of its lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Holder {
    /// The member.
    pub worker: WorkerId,
    /// Its incarnation when it was granted the lease.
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
    /// With `released`: the member the holder handed the lease to.
    pub reserved: Option<WorkerId>,
    /// The newest state version the voter knows of.
    pub version: u64,
}

/// A voter's decision: the reply, and the state to store before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vote {
    /// The reply to send once `store` is stored.
    pub reply: LeaseReply,
    /// The new durable state, if the decision changes it. Store it, hand it
    /// to [`LeaseVoter::stored`], then send the reply; if it cannot be
    /// stored, send nothing.
    pub store: Option<VoterDurable>,
}

/// One voter of a lease.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LeaseVoter {
    durable: VoterDurable,
    /// Members whose current lifetime membership declared dead or gone.
    dead: BTreeSet<WorkerId>,
    /// The incarnation each member is known to run now.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
}

impl LeaseVoter {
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
        self.durable = durable;
    }

    /// The state to store if the voter learns of state version `version`
    /// on its own; `None` if it knows it already.
    pub fn observe_version(&self, version: u64) -> Option<VoterDurable> {
        (version > self.durable.version).then_some(VoterDurable {
            version,
            ..self.durable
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

    /// The member this voter granted the lease to, if it holds it still:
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

    /// Whether the voter would grant `candidate` a new token now, or
    /// `token`, if the request names one.
    ///
    /// A reservation is made at `highest` and binds the next epoch only: a
    /// token past that epoch shows that the next epoch was asked for, which
    /// takes a majority of pre-votes, so the reservation was used or passed
    /// over elsewhere, and binds no longer.
    fn check(
        &self,
        candidate: WorkerId,
        version: u64,
        token: Option<Stamp>,
    ) -> Result<(), Refusal> {
        let d = &self.durable;
        if version < d.version {
            return Err(Refusal::Behind { version: d.version });
        }
        if d.released {
            if let Some(successor) = d.reserved
                && successor != candidate
                && !self.dead.contains(&successor)
                && token.is_none_or(|t| t <= next_token(d.highest))
            {
                return Err(Refusal::Reserved { successor });
            }
        } else if let Some(h) = d.holder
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
    fn grant(&self, from: WorkerId, round: RoundId, token: Stamp, version: u64) -> Vote {
        let d = self.durable;
        let refused = |refusal| Vote {
            reply: LeaseReply::Refused {
                round,
                refusal,
                highest: d.highest,
            },
            store: None,
        };
        if let Err(r) = self.check(from, version, Some(token)) {
            return refused(r);
        }
        if token <= d.highest {
            return refused(Refusal::Stale);
        }
        Vote {
            reply: LeaseReply::Granted { round, token },
            store: Some(VoterDurable {
                highest: token,
                holder: Some(Holder {
                    worker: from,
                    incarnation: round.incarnation,
                }),
                released: false,
                reserved: None,
                version: d.version.max(version),
            }),
        }
    }

    /// The decision on a grant or confirm of the token this voter granted
    /// to `from` already: yes, and the version raised, unless the holder's
    /// state is behind or it released the lease.
    fn again(&self, round: RoundId, token: Stamp, version: u64) -> Vote {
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
                reply: LeaseReply::Refused {
                    round,
                    refusal,
                    highest: d.highest,
                },
                store: None,
            },
            None => Vote {
                reply: LeaseReply::Granted { round, token },
                store: (version > d.version).then_some(VoterDurable { version, ..d }),
            },
        }
    }

    /// Decides on `request` from candidate `from`. Changes nothing: the
    /// [`Vote`] says what to store before the reply leaves.
    pub fn vote(&self, from: WorkerId, request: &LeaseRequest) -> Vote {
        let d = self.durable;
        match *request {
            LeaseRequest::PreVote { round, version } => Vote {
                reply: LeaseReply::PreVote {
                    round,
                    refusal: self.check(from, version, None).err(),
                    highest: d.highest,
                },
                store: None,
            },
            LeaseRequest::Grant {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    // A copy of a grant already given.
                    self.again(round, token, version)
                } else {
                    self.grant(from, round, token, version)
                }
            }
            LeaseRequest::Confirm {
                round,
                token,
                version,
            } => {
                if self.of_record(from, round, token) {
                    self.again(round, token, version)
                } else if token > d.highest {
                    // A grant that a majority gave without this voter: the
                    // confirm asks for it, under the same checks as a grant
                    // that arrives late.
                    self.grant(from, round, token, version)
                } else {
                    Vote {
                        reply: LeaseReply::Refused {
                            round,
                            refusal: Refusal::Superseded,
                            highest: d.highest,
                        },
                        store: None,
                    }
                }
            }
            LeaseRequest::Release {
                round,
                token,
                successor,
            } => {
                let released = VoterDurable {
                    released: true,
                    reserved: successor,
                    ..d
                };
                if self.of_record(from, round, token) {
                    Vote {
                        reply: LeaseReply::Released { round },
                        store: (released != d).then_some(released),
                    }
                } else if token > d.highest && self.check(from, u64::MAX, Some(token)).is_ok() {
                    // A token this voter never granted, which a grant could
                    // still bring: it takes the release first, so that the
                    // grant, should it arrive, finds the token used.
                    Vote {
                        reply: LeaseReply::Released { round },
                        store: Some(VoterDurable {
                            highest: token,
                            holder: Some(Holder {
                                worker: from,
                                incarnation: round.incarnation,
                            }),
                            ..released
                        }),
                    }
                } else {
                    Vote {
                        reply: LeaseReply::Refused {
                            round,
                            refusal: Refusal::Superseded,
                            highest: d.highest,
                        },
                        store: None,
                    }
                }
            }
        }
    }

    /// Decides on `request`, stores at once and returns the reply: for
    /// callers whose storage cannot fail, such as simulations.
    pub fn handle(&mut self, from: WorkerId, request: &LeaseRequest) -> LeaseReply {
        let vote = self.vote(from, request);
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
    /// Members that voters named as holders in refusals.
    held_by: BTreeSet<WorkerId>,
    /// A member a voter named as the successor it reserved the lease for.
    reserved_for: Option<WorkerId>,
}

impl Round {
    fn new(id: RoundId) -> Self {
        Self {
            id,
            age: 0,
            quiet: 0,
            yes: BTreeSet::new(),
            no: BTreeSet::new(),
            held_by: BTreeSet::new(),
            reserved_for: None,
        }
    }

    fn answered(&self, voter: WorkerId) -> bool {
        self.yes.contains(&voter) || self.no.contains(&voter)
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
    /// Holding `token`; `unconfirmed` rounds since the grant or the last
    /// successful confirm; a confirm round, if one is under way.
    Holding {
        token: Stamp,
        unconfirmed: u64,
        confirm: Option<Round>,
    },
    /// Releasing `token`, or reserving it for `successor`; then idle for
    /// `then` rounds.
    Releasing {
        round: Round,
        token: Stamp,
        successor: Option<WorkerId>,
        then: u64,
    },
}

/// One member that may hold the lease.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseCandidate {
    id: WorkerId,
    config: LeaseConfig,
    rank: u32,
    incarnation: Incarnation,
    version: u64,
    /// The newest token it has seen.
    highest: Stamp,
    /// The newest token it asked for.
    last: Option<Stamp>,
    /// A member that a voter names as holder said it is back, while this
    /// one did not hold the lease: once idle, it releases `last`.
    stray: bool,
    next_round: u64,
    state: State,
}

impl LeaseCandidate {
    /// A candidate on worker `id`, in its lifetime `incarnation`, with
    /// succession rank `rank` (0 is the most preferred). Its first attempt
    /// comes after `rank × step` rounds.
    pub fn new(id: WorkerId, incarnation: Incarnation, config: LeaseConfig, rank: u32) -> Self {
        let wait = u64::from(rank) * config.step;
        Self {
            id,
            config,
            rank,
            incarnation,
            version: 0,
            highest: Stamp::default(),
            last: None,
            stray: false,
            next_round: 0,
            state: State::Idle { wait },
        }
    }

    /// The worker this candidate runs on.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// The candidate's succession rank.
    pub fn rank(&self) -> u32 {
        self.rank
    }

    /// The candidate's lease configuration.
    pub fn config(&self) -> &LeaseConfig {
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

    /// Takes over what an earlier candidate of the same lifetime knew: its
    /// round numbers, so that a late reply to one of its rounds never
    /// matches one of this candidate's, the newest token it saw, and the
    /// last token it asked for, which it releases when asked to.
    pub fn continue_from(&mut self, earlier: &LeaseCandidate) {
        self.next_round = self.next_round.max(earlier.next_round);
        self.highest = self.highest.max(earlier.highest);
        self.last = self.last.max(earlier.last);
        self.version = self.version.max(earlier.version);
    }

    /// The token under which this member may act, if it holds the lease.
    /// Check it before every action.
    pub fn holding(&self) -> Option<Stamp> {
        match self.state {
            State::Holding { token, .. } => Some(token),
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

    fn new_round(&mut self) -> Round {
        self.next_round += 1;
        Round::new(RoundId {
            incarnation: self.incarnation,
            seq: self.next_round,
        })
    }

    fn to_all(&self, request: LeaseRequest) -> Vec<Output> {
        self.config
            .voters
            .iter()
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    fn request(&self) -> Option<(&Round, LeaseRequest)> {
        let version = self.version;
        Some(match &self.state {
            State::Idle { .. } | State::Holding { confirm: None, .. } => return None,
            State::PreVote { round } => (
                round,
                LeaseRequest::PreVote {
                    round: round.id,
                    version,
                },
            ),
            State::Grant { round, token } => (
                round,
                LeaseRequest::Grant {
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
                LeaseRequest::Confirm {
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
                LeaseRequest::Release {
                    round: round.id,
                    token: *token,
                    successor: *successor,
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

    /// Sends the current round's request to every voter.
    fn send_round(&self) -> Vec<Output> {
        self.request()
            .map(|(_, r)| self.to_all(r))
            .unwrap_or_default()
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

    /// Releases `token` to every voter, reserving the lease for
    /// `successor` if given, then waits `then` rounds.
    fn start_release(
        &mut self,
        token: Stamp,
        successor: Option<WorkerId>,
        then: u64,
    ) -> Vec<Output> {
        if self.last.is_none_or(|last| token >= last) {
            self.stray = false;
        }
        let round = self.new_round();
        self.state = State::Releasing {
            round,
            token,
            successor,
            then,
        };
        self.send_round()
    }

    /// The token to release when giving up what this candidate may hold at
    /// some voter: the newest it asked for. A voter that keeps an older
    /// one of this lifetime takes the newer release over it.
    fn last_token(&self, token: Stamp) -> Stamp {
        self.last.map_or(token, |t| t.max(token))
    }

    /// A failed attempt: tells the holders that blocked it that this
    /// candidate is back, nudges a successor that a reservation waits for,
    /// and releases what a grant round may have left at voters.
    fn fail_attempt(&mut self) -> Vec<Output> {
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
        for &h in round.held_by.iter().filter(|&&h| h != self.id) {
            out.push(Output::Peer(
                h,
                PeerMessage::Back {
                    rank: self.rank,
                    version: self.version,
                },
            ));
        }
        if let Some(s) = round.reserved_for.filter(|&s| s != self.id) {
            out.push(Output::Peer(
                s,
                PeerMessage::TakeOver {
                    token: self.highest,
                },
            ));
        }
        match (token, self.last) {
            (Some(token), _) => {
                let last = self.last_token(token);
                out.extend(self.start_release(last, None, then));
            }
            (None, Some(last)) if self.stray => {
                out.extend(self.start_release(last, None, then));
            }
            _ => {}
        }
        out
    }

    /// The candidate is idle again after a release round: if a member said
    /// it is back meanwhile, the newest token is released again.
    fn released(&mut self, then: u64) -> Vec<Output> {
        self.state = State::Idle { wait: then };
        match self.last {
            Some(last) if self.stray => self.start_release(last, None, then),
            _ => Vec::new(),
        }
    }

    /// Stops holding `token` for `reason`, and releases it: then it waits
    /// `then` rounds before it asks again.
    fn stop(&mut self, token: Stamp, reason: StopReason, then: u64) -> Vec<Output> {
        let mut out = vec![Output::Event(LeaseEvent::Stopped { token, reason })];
        let last = self.last_token(token);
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
            State::Releasing { round, then, .. } => {
                round.age += 1;
                if round.age >= attempt {
                    let then = *then;
                    return self.released(then);
                }
                self.resend_due(resend)
            }
            State::Holding {
                token,
                unconfirmed,
                confirm,
            } => {
                let token = *token;
                *unconfirmed += 1;
                let stop_after = self.config.stop_after;
                if stop_after > 0 && *unconfirmed > stop_after {
                    let then = self.after_failure();
                    return self.stop(token, StopReason::Unconfirmed, then);
                }
                let every = self.config.confirm_every;
                if confirm.is_some() {
                    if let Some(round) = confirm {
                        round.age += 1;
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
        let Some((round, request)) = self.request() else {
            return Vec::new();
        };
        self.config
            .voters
            .iter()
            .filter(|&&v| !round.answered(v))
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    /// Handles a reply from voter `from`. Replies from non-voters, to other
    /// rounds, or repeated, are ignored.
    pub fn handle(&mut self, from: WorkerId, reply: LeaseReply) -> Vec<Output> {
        if self.config.voters.binary_search(&from).is_err() {
            return Vec::new();
        }
        if let LeaseReply::PreVote { highest, .. } | LeaseReply::Refused { highest, .. } = reply {
            self.highest = self.highest.max(highest);
        }
        if self.answers_older_copy(&reply) {
            // The voter's version is one this candidate has reached: the
            // refusal answers an older copy of the request, sent before the
            // version rose. The voter stays unanswered, so the current copy
            // is sent to it again.
            return Vec::new();
        }
        let quorum = self.config.quorum();
        let most_no = self.config.voters.len() - quorum;
        let behind = self.is_behind(&reply);
        let floor = self.last_token(self.highest);
        let ok = match (&self.state, &reply) {
            (
                State::PreVote { .. },
                LeaseReply::PreVote {
                    refusal, highest, ..
                },
            ) => match refusal {
                None => true,
                // The voter keeps a reservation made at its `highest`, but
                // this candidate knows a newer token: the grant will name a
                // token past the reserved epoch, which the voter takes past
                // the reservation.
                Some(Refusal::Reserved { .. }) => floor > *highest,
                Some(_) => false,
            },
            (State::Grant { token, .. }, LeaseReply::Granted { token: t, .. })
            | (State::Holding { token, .. }, LeaseReply::Granted { token: t, .. }) => t == token,
            (State::Releasing { .. }, LeaseReply::Released { .. }) => true,
            _ => false,
        };
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        if round.id != reply.round() || round.answered(from) {
            return Vec::new();
        }
        match reply {
            LeaseReply::PreVote {
                refusal: Some(Refusal::Held { holder }),
                ..
            }
            | LeaseReply::Refused {
                refusal: Refusal::Held { holder },
                ..
            } => {
                round.held_by.insert(holder);
            }
            LeaseReply::PreVote {
                refusal: Some(Refusal::Reserved { successor }),
                ..
            }
            | LeaseReply::Refused {
                refusal: Refusal::Reserved { successor },
                ..
            } => round.reserved_for = Some(successor),
            _ => {}
        }
        if ok {
            round.yes.insert(from);
        } else {
            round.no.insert(from);
        }
        let (yes, no) = (round.yes.len(), round.no.len());
        match &self.state {
            // A voter knows a newer state version: a grant under this one
            // would be stopped at the first confirm, so the attempt ends
            // until the candidate's version catches up.
            State::PreVote { .. } | State::Grant { .. } if behind => self.fail_attempt(),
            State::PreVote { .. } => {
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
                    self.stray = false;
                    self.state = State::Holding {
                        token,
                        unconfirmed: 0,
                        confirm: None,
                    };
                    vec![Output::Event(LeaseEvent::Acquired { token })]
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
                    self.state = State::Holding {
                        token,
                        unconfirmed: 0,
                        confirm: None,
                    };
                    vec![Output::Event(LeaseEvent::Confirmed { token })]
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
                        Some(s) => vec![
                            Output::Peer(s, PeerMessage::TakeOver { token }),
                            Output::Event(LeaseEvent::HandedOver {
                                token,
                                successor: s,
                            }),
                        ],
                        None => vec![Output::Event(LeaseEvent::Released { token })],
                    };
                    out.extend(self.released(then));
                    out
                } else if no > most_no {
                    self.released(then)
                } else {
                    Vec::new()
                }
            }
            State::Idle { .. } => Vec::new(),
        }
    }

    /// Whether `reply` refuses with `behind` a version this candidate has
    /// reached: it answers a copy of a request sent before the candidate's
    /// version rose, and says nothing about the candidate's state now.
    fn answers_older_copy(&self, reply: &LeaseReply) -> bool {
        matches!(
            reply,
            LeaseReply::Refused {
                refusal: Refusal::Behind { version },
                ..
            } | LeaseReply::PreVote {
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
    fn is_behind(&self, reply: &LeaseReply) -> bool {
        matches!(
            reply,
            LeaseReply::Refused {
                refusal: Refusal::Behind { version },
                ..
            } | LeaseReply::PreVote {
                refusal: Some(Refusal::Behind { version }),
                ..
            } if *version > self.version
        )
    }

    /// Handles a message from another candidate.
    pub fn handle_peer(&mut self, from: WorkerId, msg: PeerMessage) -> Vec<Output> {
        match msg {
            PeerMessage::Back { rank, version } => {
                if from == self.id {
                    return Vec::new();
                }
                match self.state {
                    State::Holding { .. } if rank < self.rank && version >= self.version => {
                        self.hand_over(from)
                    }
                    State::Holding { .. } => Vec::new(),
                    // A voter still names this member as holder, of a token
                    // it no longer holds: release the newest it asked for,
                    // which that voter takes over whatever older token it
                    // keeps for this member; now if idle, else once idle.
                    State::Idle { wait } => match self.last {
                        Some(last) => self.start_release(last, None, wait),
                        None => Vec::new(),
                    },
                    _ => {
                        self.stray = self.last.is_some();
                        Vec::new()
                    }
                }
            }
            PeerMessage::TakeOver { token } => {
                self.highest = self.highest.max(token);
                if self.is_idle() {
                    self.start_attempt()
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Takes in a token learned outside the voters' replies: the holder
    /// that another member announces, or the newest token a sink refused an
    /// effect for. A holder of an older token stops: it is superseded.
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
    /// answers that the token is still theirs, [`LeaseEvent::Confirmed`]
    /// follows. Narrows, before an effect on a sink that cannot check
    /// tokens, the time in which a newer holder may exist unknown to this
    /// one; it cannot close it. Does nothing unless holding.
    pub fn confirm(&mut self) -> Vec<Output> {
        if self.holding().is_none() {
            return Vec::new();
        }
        self.start_confirm()
    }

    fn give_up(&mut self, successor: Option<WorkerId>) -> Vec<Output> {
        let State::Holding { token, .. } = self.state else {
            return Vec::new();
        };
        let reason = match successor {
            Some(successor) => StopReason::HandingOver { successor },
            None => StopReason::Released,
        };
        let mut out = vec![Output::Event(LeaseEvent::Stopped { token, reason })];
        let then = self.after_failure();
        out.extend(self.start_release(token, successor, then));
        out
    }

    /// Stops acting and releases the lease, so the next candidate need not
    /// wait for anything. Does nothing unless holding.
    pub fn release(&mut self) -> Vec<Output> {
        self.give_up(None)
    }

    /// Stops acting and reserves the lease for `successor`, which is told
    /// to ask once a majority has reserved it. Does nothing unless holding.
    pub fn hand_over(&mut self, successor: WorkerId) -> Vec<Output> {
        self.give_up(Some(successor))
    }

    /// Gives up an attempt under way, for a member that no longer wants
    /// the lease: after a grant was asked for, it releases the token, so
    /// that no voter keeps a grant of it and a late grant finds it used.
    /// Does nothing while holding or releasing.
    pub fn abandon(&mut self) -> Vec<Output> {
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
                let last = self.last_token(token);
                self.start_release(last, None, then)
            }
            None => Vec::new(),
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
/// for good.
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
