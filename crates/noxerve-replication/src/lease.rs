//! State kind `lease`: a fenced lease held by a majority of a fixed set of
//! voters, so that at most one member acts at a time.
//!
//! Two state machines take part. A [`LeaseVoter`] runs on each voter of the
//! replica set and decides whom it votes for. A [`LeaseCandidate`] runs on
//! every member that may hold the lease; it asks for the lease, renews it
//! while it holds it, and releases or hands it over. A third, small one, the
//! [`SinkFence`], runs wherever the holder's effects land.
//!
//! # The rules
//!
//! - **Succession.** Candidates are ordered by a rank, from placement
//!   ([`succession`]). A candidate of rank `r` waits `r × step` before each
//!   attempt, so the preferred live candidate asks first and wins without a
//!   race. A holder yields to an earlier candidate once that candidate is
//!   back: the candidate tells the holder ([`PeerMessage::Back`]), and the
//!   holder hands the lease over.
//! - **Majority votes.** Grant, renewal and release each need a majority of
//!   the voters. Each grant carries a fencing token, a [`Stamp`], strictly
//!   larger than every token granted before it.
//! - **The holder stops first.** The holder's deadline is
//!   `lease − margin`, counted from the start of the round that granted or
//!   last renewed the lease, on its own monotonic clock. A voter promises the
//!   lease for `lease`, counted from when the request reached it, on its own
//!   clock. With clock rates within `±ρ` of each other's true rate, the
//!   holder stops before any voter of its majority can vote for someone else
//!   if `ρ ≤ margin / (2 × lease − margin)` ([`LeaseConfig::max_drift_ppm`]).
//!   The deadline alone keeps the lease safe. A holder stops before it only
//!   when a voter knows a newer state version than its own; every other
//!   refusal of a renewal counts against the round.
//! - **Voters stay honest.** A voter that restarts (a new [`BootId`] on its
//!   clock) refuses every grant for one lease period, because it no longer
//!   knows what it promised. A voter refuses a candidate whose state version
//!   is behind its own. A pre-vote changes nothing on a voter.
//! - **Planned handover.** The holder stops acting, then asks the voters to
//!   reserve the lease for a named successor. A voter that holds a
//!   reservation grants only to that successor, at once and without waiting
//!   for the lease to expire, so there is neither an overlap nor a gap.
//! - **Fencing at the sink.** Effects outside the group carry the holder's
//!   token and an id; a [`SinkFence`] takes each id at most once and refuses
//!   tokens older than the newest it has seen.
//!
//! # Time
//!
//! Nothing here reads a clock. Every call takes an [`Instant`]: a reading
//! of the caller's monotonic clock, tagged with the [`BootId`] of the
//! process lifetime it belongs to. Readings from different boots are never
//! compared. Durations are in the same unit as the readings.
//!
//! # Durable state
//!
//! A voter's [`VoterDurable`] (the newest token it voted for, its holder,
//! and the state version) must survive restarts: the caller stores it
//! before sending a reply that changed it. Everything else is lost on a
//! restart, which is why a restarted voter waits one lease period.

use std::collections::BTreeSet;

use noxerve_placement::{ClusterSalt, View, WorkerId, place};

use crate::{Error, Incarnation, Stamp};

/// Identifies one lifetime of a process's monotonic clock: the process's
/// [`Incarnation`]. A restart gives a new one.
pub type BootId = Incarnation;

/// A reading of a monotonic clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Instant {
    /// The process lifetime the reading belongs to.
    pub boot: BootId,
    /// The reading, in the caller's unit.
    pub at: u64,
}

impl Instant {
    /// A reading `at` of the clock of boot `boot`.
    pub fn new(boot: BootId, at: u64) -> Self {
        Self { boot, at }
    }
}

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

/// The voters and timing of one lease.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseConfig {
    voters: Vec<WorkerId>,
    lease: u64,
    margin: u64,
    step: u64,
    renew_every: u64,
    retry: u64,
    resend: u64,
}

impl LeaseConfig {
    /// A lease over `voters` lasting `lease`, of which the holder uses
    /// `lease − margin`. Defaults: `step = lease / 10`, a renewal round every
    /// `lease / 3`, a new attempt `lease / 2` after a failed one, and
    /// requests resent every `lease / 20` until answered.
    pub fn new(
        voters: impl IntoIterator<Item = WorkerId>,
        lease: u64,
        margin: u64,
    ) -> Result<Self, Error> {
        let voters: BTreeSet<_> = voters.into_iter().collect();
        if voters.is_empty() {
            return Err(Error::NoVoters);
        }
        let this = Self {
            voters: voters.into_iter().collect(),
            lease,
            margin,
            step: lease / 10,
            renew_every: lease / 3,
            retry: lease / 2,
            resend: (lease / 20).max(1),
        };
        this.check()
    }

    fn check(self) -> Result<Self, Error> {
        if self.margin == 0
            || self.margin >= self.lease
            || self.renew_every == 0
            || self.renew_every >= self.lease - self.margin
        {
            return Err(Error::LeaseTiming {
                lease: self.lease,
                margin: self.margin,
                renew_every: self.renew_every,
            });
        }
        Ok(self)
    }

    /// Sets the wait per rank before an attempt.
    pub fn with_step(mut self, step: u64) -> Self {
        self.step = step;
        self
    }

    /// Sets the time between the starts of two renewal rounds. It must be
    /// shorter than `lease − margin`.
    pub fn with_renew_every(mut self, renew_every: u64) -> Result<Self, Error> {
        self.renew_every = renew_every;
        self.check()
    }

    /// Sets the wait before a new attempt after a failed one (the rank's
    /// wait comes on top).
    pub fn with_retry(mut self, retry: u64) -> Self {
        self.retry = retry;
        self
    }

    /// Sets the time after which unanswered requests are sent again.
    pub fn with_resend(mut self, resend: u64) -> Self {
        self.resend = resend.max(1);
        self
    }

    /// The voters, sorted.
    pub fn voters(&self) -> &[WorkerId] {
        &self.voters
    }

    /// Votes needed: a majority of the voters.
    pub fn quorum(&self) -> usize {
        self.voters.len() / 2 + 1
    }

    /// How long a voter's promise lasts.
    pub fn lease(&self) -> u64 {
        self.lease
    }

    /// How much shorter the holder's deadline is than the lease.
    pub fn margin(&self) -> u64 {
        self.margin
    }

    /// The holder's own deadline after the start of a round: `lease − margin`.
    pub fn hold(&self) -> u64 {
        self.lease - self.margin
    }

    /// The wait per rank before an attempt.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// The time between the starts of two renewal rounds.
    pub fn renew_every(&self) -> u64 {
        self.renew_every
    }

    /// The largest relative clock-rate error, in parts per million, under
    /// which the holder always stops before another candidate can be
    /// granted the lease: `margin / (2 × lease − margin)`.
    pub fn max_drift_ppm(&self) -> u64 {
        let m = u128::from(self.margin);
        let l = u128::from(self.lease);
        (m * 1_000_000 / (2 * l - m)) as u64
    }
}

/// The ranking of `view`'s members as holders of the lease `name`, best
/// first: a member's rank is its position. Every member computes the same
/// order.
pub fn succession(salt: &ClusterSalt, view: &View, name: &[u8]) -> Vec<WorkerId> {
    place(salt, view, b"noxerve lease", name, view.members().len())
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
    /// "Extend my lease." Sent by the holder.
    Renew {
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
        /// The holder's token.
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
            | Self::Renew { round, .. }
            | Self::Release { round, .. } => *round,
        }
    }
}

/// Why a voter said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// The voter restarted less than one lease period ago.
    Restarting,
    /// The candidate's state version is behind the voter's.
    Behind {
        /// The voter's version.
        version: u64,
    },
    /// The voter's promise to another holder has not expired.
    Held {
        /// That holder.
        holder: WorkerId,
    },
    /// The lease is reserved for another member.
    Reserved {
        /// That member.
        successor: WorkerId,
    },
    /// The token is not newer than the newest the voter has voted for.
    Stale,
    /// The token of a renewal or release is no longer the voter's newest,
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
        /// The newest token the voter has voted for.
        highest: Stamp,
    },
    /// The grant or renewal was accepted.
    Granted {
        /// Matches the request.
        round: RoundId,
        /// The token accepted.
        token: Stamp,
    },
    /// The release was applied, or had already been.
    Released {
        /// Matches the request.
        round: RoundId,
    },
    /// The grant, renewal or release was refused.
    Refused {
        /// Matches the request.
        round: RoundId,
        /// Why.
        refusal: Refusal,
        /// The newest token the voter has voted for.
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

/// A message between candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeerMessage {
    /// From a candidate to the holder named in its refusals: "I am back,
    /// at this rank and state version". The holder yields if the sender
    /// ranks earlier and is not behind.
    Back {
        /// The sender's rank.
        rank: u32,
        /// The sender's state version.
        version: u64,
    },
    /// From a former holder to its successor, once a majority reserved the
    /// lease for it: "ask now".
    TakeOver {
        /// The former holder's token.
        token: Stamp,
    },
}

/// Why a holder stopped acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Its deadline passed before a renewal succeeded.
    Expired,
    /// A voter knows a newer state version than the holder's own: the
    /// holder's state is behind.
    Behind,
    /// It released the lease.
    Released,
    /// It is handing the lease over to `successor`.
    HandingOver {
        /// The member the lease goes to.
        successor: WorkerId,
    },
}

/// Something the caller should know about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseEvent {
    /// This member holds the lease under `token` until `deadline` and may
    /// act from now on.
    Acquired {
        /// The fencing token.
        token: Stamp,
        /// When the holder must stop unless renewed.
        deadline: Instant,
    },
    /// The lease was renewed; the deadline moved.
    Renewed {
        /// The fencing token.
        token: Stamp,
        /// The new deadline.
        deadline: Instant,
    },
    /// This member must stop acting now.
    Stopped {
        /// The token it held.
        token: Stamp,
        /// Why.
        reason: StopReason,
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

/// The part of a voter's state that must survive restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VoterDurable {
    /// The newest token the voter has voted for.
    pub highest: Stamp,
    /// The member it voted for under `highest`.
    pub holder: Option<WorkerId>,
    /// The newest state version the voter knows of.
    pub version: u64,
}

/// One voter of a lease.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseVoter {
    lease: u64,
    durable: VoterDurable,
    boot: BootId,
    /// Grants are refused before this time (after a restart).
    quiet_until: Option<u64>,
    /// The promise to `durable.holder` lasts until this time.
    promise_until: Option<u64>,
    /// The lease is reserved for this member until this time.
    reserved: Option<(WorkerId, u64)>,
}

impl LeaseVoter {
    /// A voter that has never voted, for leases lasting `lease`, first
    /// started at `now`.
    pub fn new(lease: u64, now: Instant) -> Self {
        Self {
            lease,
            durable: VoterDurable::default(),
            boot: now.boot,
            quiet_until: None,
            promise_until: None,
            reserved: None,
        }
    }

    /// A voter restarted at `now` with the durable state it stored. It
    /// refuses grants for one lease period.
    pub fn recover(lease: u64, durable: VoterDurable, now: Instant) -> Self {
        Self {
            lease,
            durable,
            boot: now.boot,
            quiet_until: Some(now.at.saturating_add(lease)),
            promise_until: None,
            reserved: None,
        }
    }

    /// The state to store durably.
    pub fn durable(&self) -> VoterDurable {
        self.durable
    }

    /// Raises the voter's state version, for a voter that learns of newer
    /// state on its own.
    pub fn observe_version(&mut self, version: u64) {
        self.durable.version = self.durable.version.max(version);
    }

    /// Whether the voter refuses grants at `now` because it restarted.
    pub fn is_quiet(&self, now: Instant) -> bool {
        now.boot != self.boot || self.quiet_until.is_some_and(|q| now.at < q)
    }

    /// The member this voter has a promise to at `now`, if the promise has
    /// not expired.
    pub fn promised(&self, now: Instant) -> Option<WorkerId> {
        if now.boot != self.boot {
            return None;
        }
        self.promise_until
            .filter(|&u| now.at < u)
            .and(self.durable.holder)
    }

    /// A reading from a new boot means the process restarted: everything
    /// not durable is gone.
    fn observe_clock(&mut self, now: Instant) {
        if now.boot != self.boot {
            *self = Self::recover(self.lease, self.durable, now);
        }
    }

    /// Whether the voter would grant `candidate` a new token now.
    fn check(&self, candidate: WorkerId, version: u64, now: u64) -> Result<(), Refusal> {
        if self.quiet_until.is_some_and(|q| now < q) {
            return Err(Refusal::Restarting);
        }
        if version < self.durable.version {
            return Err(Refusal::Behind {
                version: self.durable.version,
            });
        }
        if let (Some(until), Some(holder)) = (self.promise_until, self.durable.holder)
            && now < until
            && holder != candidate
        {
            return Err(Refusal::Held { holder });
        }
        if let Some((successor, until)) = self.reserved
            && now < until
            && successor != candidate
        {
            return Err(Refusal::Reserved { successor });
        }
        Ok(())
    }

    /// Whether `token` from `from` is the one this voter last voted for.
    fn of_record(&self, from: WorkerId, token: Stamp) -> bool {
        self.durable.holder == Some(from) && self.durable.highest == token
    }

    fn promise(&mut self, from: WorkerId, token: Stamp, version: u64, now: u64) {
        self.durable.highest = token;
        self.durable.holder = Some(from);
        self.durable.version = self.durable.version.max(version);
        self.promise_until = Some(now.saturating_add(self.lease));
        self.reserved = None;
    }

    /// Handles a request from candidate `from` at `now` and returns the
    /// reply.
    pub fn handle(&mut self, from: WorkerId, request: LeaseRequest, now: Instant) -> LeaseReply {
        self.observe_clock(now);
        let at = now.at;
        let highest = self.durable.highest;
        let refused = |round, refusal| LeaseReply::Refused {
            round,
            refusal,
            highest,
        };
        match request {
            LeaseRequest::PreVote { round, version } => LeaseReply::PreVote {
                round,
                refusal: self.check(from, version, at).err(),
                highest,
            },
            LeaseRequest::Grant {
                round,
                token,
                version,
            } => {
                // A repeated grant from the holder of record is a renewal.
                let result = if self.of_record(from, token) {
                    self.renewable(version)
                } else {
                    self.check(from, version, at).and_then(|()| {
                        if token > highest {
                            Ok(())
                        } else {
                            Err(Refusal::Stale)
                        }
                    })
                };
                match result {
                    Ok(()) => {
                        self.promise(from, token, version, at);
                        LeaseReply::Granted { round, token }
                    }
                    Err(r) => refused(round, r),
                }
            }
            LeaseRequest::Renew {
                round,
                token,
                version,
            } => {
                let result = if self.of_record(from, token) {
                    self.renewable(version)
                } else if token > highest {
                    // A grant that a majority gave without this voter: the
                    // renewal asks for the same promise, under the same
                    // checks as a grant that arrives late.
                    self.check(from, version, at)
                } else {
                    Err(Refusal::Superseded)
                };
                match result {
                    Ok(()) => {
                        self.promise(from, token, version, at);
                        LeaseReply::Granted { round, token }
                    }
                    Err(r) => refused(round, r),
                }
            }
            LeaseRequest::Release {
                round,
                token,
                successor,
            } => {
                if !self.of_record(from, token) {
                    return refused(round, Refusal::Superseded);
                }
                if self.promise_until.take().is_some() {
                    self.reserved = successor.map(|s| (s, at.saturating_add(self.lease)));
                }
                LeaseReply::Released { round }
            }
        }
    }

    /// Whether the holder of record may renew: renewals are accepted even
    /// while restarting, since they extend a promise to the member the voter
    /// already voted for and to nobody else.
    fn renewable(&self, version: u64) -> Result<(), Refusal> {
        if version < self.durable.version {
            return Err(Refusal::Behind {
                version: self.durable.version,
            });
        }
        if self.reserved.is_some() {
            // The holder of record handed the lease over already.
            return Err(Refusal::Superseded);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Candidate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Round {
    id: RoundId,
    started: u64,
    yes: BTreeSet<WorkerId>,
    no: BTreeSet<WorkerId>,
}

impl Round {
    fn new(id: RoundId, started: u64) -> Self {
        Self {
            id,
            started,
            yes: BTreeSet::new(),
            no: BTreeSet::new(),
        }
    }

    fn answered(&self, voter: WorkerId) -> bool {
        self.yes.contains(&voter) || self.no.contains(&voter)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum State {
    /// Not holding; the next attempt starts at `next`.
    Idle { next: u64 },
    /// Asking whether a majority would grant.
    PreVote {
        round: Round,
        holder: Option<WorkerId>,
    },
    /// Asking a majority to grant `token`.
    Grant { round: Round, token: Stamp },
    /// Holding `token` until `deadline`.
    Holding {
        token: Stamp,
        deadline: u64,
        next_renew: u64,
        renew: Option<Round>,
    },
    /// Stopped; dropping the lease, or reserving it for `successor`.
    Releasing {
        round: Round,
        token: Stamp,
        successor: Option<WorkerId>,
    },
}

/// One member that may hold the lease.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeaseCandidate {
    id: WorkerId,
    config: LeaseConfig,
    rank: u32,
    epoch: u64,
    boot: BootId,
    version: u64,
    highest: Stamp,
    next_round: u64,
    last_send: u64,
    state: State,
}

impl LeaseCandidate {
    /// A candidate on worker `id` with succession rank `rank` (0 is the
    /// most preferred), making tokens at view epoch `epoch`, started at
    /// `now`. Its first attempt is at `now + rank × step`.
    pub fn new(id: WorkerId, config: LeaseConfig, rank: u32, epoch: u64, now: Instant) -> Self {
        let next = now.at + u64::from(rank) * config.step;
        Self {
            id,
            config,
            rank,
            epoch,
            boot: now.boot,
            version: 0,
            highest: Stamp::default(),
            next_round: 0,
            last_send: now.at,
            state: State::Idle { next },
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

    /// The candidate's state version.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Raises the state version reported to voters.
    pub fn set_version(&mut self, version: u64) {
        self.version = self.version.max(version);
    }

    /// How many rounds the candidate has numbered in its incarnation.
    pub fn rounds(&self) -> u64 {
        self.next_round
    }

    /// Numbers the candidate's rounds after `rounds`: for a candidate that
    /// replaces another of the same incarnation, so that a late reply to a
    /// round of the one it replaces never matches a round of its own.
    pub fn resume_rounds(&mut self, rounds: u64) {
        self.next_round = self.next_round.max(rounds);
    }

    /// The token under which this member may act at `now`, if it holds the
    /// lease. Check it before every action.
    pub fn holding(&self, now: Instant) -> Option<Stamp> {
        match self.state {
            State::Holding {
                token, deadline, ..
            } if now.boot == self.boot && now.at < deadline => Some(token),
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

    /// The holder's current deadline, if it holds the lease.
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Holding { deadline, .. } => Some(Instant::new(self.boot, deadline)),
            _ => None,
        }
    }

    /// The next time [`tick`](Self::tick) has something to do.
    pub fn next_wake(&self) -> Instant {
        let at = match &self.state {
            State::Idle { next } => *next,
            State::PreVote { round, .. } | State::Grant { round, .. } => {
                (round.started + self.config.hold()).min(self.last_send + self.config.resend)
            }
            State::Holding {
                deadline,
                next_renew,
                renew,
                ..
            } => {
                let resend = renew
                    .as_ref()
                    .map_or(u64::MAX, |_| self.last_send + self.config.resend);
                (*deadline).min(*next_renew).min(resend)
            }
            State::Releasing { round, .. } => {
                (round.started + self.config.lease).min(self.last_send + self.config.resend)
            }
        };
        Instant::new(self.boot, at)
    }

    fn wait(&self) -> u64 {
        u64::from(self.rank) * self.config.step
    }

    fn next_round_id(&mut self) -> RoundId {
        self.next_round += 1;
        RoundId {
            incarnation: self.boot,
            seq: self.next_round,
        }
    }

    fn round(&mut self, now: u64) -> Round {
        self.last_send = now;
        Round::new(self.next_round_id(), now)
    }

    fn to_all(&self, request: LeaseRequest) -> Vec<Output> {
        self.config
            .voters
            .iter()
            .map(|&v| Output::Request(v, request.clone()))
            .collect()
    }

    fn start_attempt(&mut self, now: u64) -> Vec<Output> {
        let round = self.round(now);
        let request = LeaseRequest::PreVote {
            round: round.id,
            version: self.version,
        };
        self.state = State::PreVote {
            round,
            holder: None,
        };
        self.to_all(request)
    }

    fn next_token(&self) -> Stamp {
        Stamp {
            epoch: self.epoch.max(self.highest.epoch),
            sequence: self.highest.sequence + 1,
        }
    }

    /// Gives up the current attempt: tells the voters that granted to drop
    /// their promise, and the holder that blocked it that this candidate is
    /// back.
    fn abandon(&mut self, now: u64) -> Vec<Output> {
        let mut out = Vec::new();
        let idle = State::Idle {
            next: now + self.config.retry + self.wait(),
        };
        match std::mem::replace(&mut self.state, idle) {
            State::Grant { round, token } => {
                let release = LeaseRequest::Release {
                    round: self.next_round_id(),
                    token,
                    successor: None,
                };
                out.extend(
                    round
                        .yes
                        .iter()
                        .map(|&v| Output::Request(v, release.clone())),
                );
            }
            State::PreVote {
                holder: Some(h), ..
            } if h != self.id => out.push(Output::Peer(
                h,
                PeerMessage::Back {
                    rank: self.rank,
                    version: self.version,
                },
            )),
            _ => {}
        }
        out
    }

    fn stop(&mut self, token: Stamp, reason: StopReason, now: u64) -> Vec<Output> {
        self.state = State::Idle {
            next: now + self.config.retry + self.wait(),
        };
        vec![Output::Event(LeaseEvent::Stopped { token, reason })]
    }

    /// Ends the holding if the deadline has passed.
    fn expire(&mut self, now: u64) -> Vec<Output> {
        match self.state {
            State::Holding {
                token, deadline, ..
            } if now >= deadline => self.stop(token, StopReason::Expired, now),
            _ => Vec::new(),
        }
    }

    /// A reading from another boot: this machine's state belongs to a
    /// process that is gone. Start over, holding nothing.
    fn observe_clock(&mut self, now: Instant) -> Vec<Output> {
        if now.boot == self.boot {
            return Vec::new();
        }
        let out = match self.state {
            State::Holding { token, .. } => vec![Output::Event(LeaseEvent::Stopped {
                token,
                reason: StopReason::Expired,
            })],
            _ => Vec::new(),
        };
        self.boot = now.boot;
        self.next_round = 0;
        self.last_send = now.at;
        self.state = State::Idle {
            next: now.at + self.wait(),
        };
        out
    }

    /// The current round's request, for voters that have not answered.
    fn resend(&mut self, now: u64) -> Vec<Output> {
        let (round, request) = match &self.state {
            State::Idle { .. } => return Vec::new(),
            State::Holding { renew: None, .. } => return Vec::new(),
            State::PreVote { round, .. } => (
                round,
                LeaseRequest::PreVote {
                    round: round.id,
                    version: self.version,
                },
            ),
            State::Grant { round, token } => (
                round,
                LeaseRequest::Grant {
                    round: round.id,
                    token: *token,
                    version: self.version,
                },
            ),
            State::Holding {
                token,
                renew: Some(round),
                ..
            } => (
                round,
                LeaseRequest::Renew {
                    round: round.id,
                    token: *token,
                    version: self.version,
                },
            ),
            State::Releasing {
                round,
                token,
                successor,
            } => (
                round,
                LeaseRequest::Release {
                    round: round.id,
                    token: *token,
                    successor: *successor,
                },
            ),
        };
        let out = self
            .config
            .voters
            .iter()
            .filter(|&&v| !round.answered(v))
            .map(|&v| Output::Request(v, request.clone()))
            .collect();
        self.last_send = now;
        out
    }

    /// Drives the timers: attempts, renewals, deadlines and resends. Call it
    /// at [`next_wake`](Self::next_wake) or later.
    pub fn tick(&mut self, now: Instant) -> Vec<Output> {
        let mut out = self.observe_clock(now);
        let at = now.at;
        out.extend(self.expire(at));
        let hold = self.config.hold();
        match &mut self.state {
            State::Idle { next } if at >= *next => {
                out.extend(self.start_attempt(at));
                return out;
            }
            State::PreVote { round, .. } | State::Grant { round, .. }
                if at >= round.started + hold =>
            {
                out.extend(self.abandon(at));
                return out;
            }
            State::Holding {
                token,
                next_renew,
                renew,
                ..
            } if at >= *next_renew => {
                let token = *token;
                *next_renew = at + self.config.renew_every;
                self.next_round += 1;
                let id = RoundId {
                    incarnation: self.boot,
                    seq: self.next_round,
                };
                *renew = Some(Round::new(id, at));
                self.last_send = at;
                out.extend(self.to_all(LeaseRequest::Renew {
                    round: id,
                    token,
                    version: self.version,
                }));
                return out;
            }
            State::Releasing { round, .. } if at >= round.started + self.config.lease => {
                self.state = State::Idle {
                    next: at + self.config.retry + self.wait(),
                };
                return out;
            }
            _ => {}
        }
        if at >= self.last_send + self.config.resend {
            out.extend(self.resend(at));
        }
        out
    }

    /// Handles a reply from voter `from` at `now`. Replies from non-voters,
    /// to other rounds, or repeated, are ignored.
    pub fn handle(&mut self, from: WorkerId, reply: LeaseReply, now: Instant) -> Vec<Output> {
        let mut out = self.observe_clock(now);
        let at = now.at;
        out.extend(self.expire(at));
        if self.config.voters.binary_search(&from).is_err() {
            return out;
        }
        if let LeaseReply::PreVote { highest, .. } | LeaseReply::Refused { highest, .. } = reply {
            self.highest = self.highest.max(highest);
        }
        if self.answers_older_copy(&reply) {
            // The voter's version is one this candidate has reached: the
            // refusal answers an older copy of the request, sent before the
            // version rose. The voter stays unanswered, so the current copy
            // is sent to it again.
            return out;
        }
        let quorum = self.config.quorum();
        let most_no = self.config.voters.len() - quorum;
        let id = reply.round();
        let round = match &mut self.state {
            State::Idle { .. } | State::Holding { renew: None, .. } => return out,
            State::PreVote { round, .. }
            | State::Grant { round, .. }
            | State::Releasing { round, .. }
            | State::Holding {
                renew: Some(round), ..
            } => round,
        };
        if round.id != id || round.answered(from) {
            return out;
        }
        let ok = match (&self.state, &reply) {
            (State::PreVote { .. }, LeaseReply::PreVote { refusal, .. }) => refusal.is_none(),
            (State::Grant { token, .. }, LeaseReply::Granted { token: t, .. })
            | (State::Holding { token, .. }, LeaseReply::Granted { token: t, .. }) => t == token,
            (State::Releasing { .. }, LeaseReply::Released { .. }) => true,
            _ => false,
        };
        let round = match &mut self.state {
            State::PreVote { round, .. }
            | State::Grant { round, .. }
            | State::Releasing { round, .. }
            | State::Holding {
                renew: Some(round), ..
            } => round,
            _ => unreachable!("checked above"),
        };
        if ok {
            round.yes.insert(from);
        } else {
            round.no.insert(from);
        }
        let (yes, no, started) = (round.yes.len(), round.no.len(), round.started);
        let behind = self.is_behind(&reply);
        match &mut self.state {
            State::PreVote { holder, .. } => {
                if let LeaseReply::PreVote {
                    refusal: Some(Refusal::Held { holder: h }),
                    ..
                } = reply
                {
                    *holder = Some(h);
                }
                if yes >= quorum {
                    let token = self.next_token();
                    let round = self.round(at);
                    let request = LeaseRequest::Grant {
                        round: round.id,
                        token,
                        version: self.version,
                    };
                    self.state = State::Grant { round, token };
                    out.extend(self.to_all(request));
                } else if no > most_no {
                    out.extend(self.abandon(at));
                }
            }
            State::Grant { token, .. } => {
                let token = *token;
                if yes >= quorum {
                    let deadline = started + self.config.hold();
                    if at >= deadline {
                        out.extend(self.abandon(at));
                    } else {
                        self.state = State::Holding {
                            token,
                            deadline,
                            next_renew: started + self.config.renew_every,
                            renew: None,
                        };
                        out.push(Output::Event(LeaseEvent::Acquired {
                            token,
                            deadline: Instant::new(self.boot, deadline),
                        }));
                    }
                } else if no > most_no {
                    out.extend(self.abandon(at));
                }
            }
            State::Holding {
                token,
                deadline,
                renew,
                ..
            } => {
                let token = *token;
                if behind {
                    out.extend(self.stop(token, StopReason::Behind, at));
                } else if yes >= quorum {
                    *deadline = (*deadline).max(started + self.config.hold());
                    *renew = None;
                    out.push(Output::Event(LeaseEvent::Renewed {
                        token,
                        deadline: Instant::new(self.boot, *deadline),
                    }));
                }
            }
            State::Releasing {
                token, successor, ..
            } => {
                let (token, successor) = (*token, *successor);
                if yes >= quorum {
                    self.state = State::Idle {
                        next: at + self.config.retry + self.wait(),
                    };
                    if let Some(s) = successor {
                        out.push(Output::Peer(s, PeerMessage::TakeOver { token }));
                        out.push(Output::Event(LeaseEvent::HandedOver {
                            token,
                            successor: s,
                        }));
                    }
                } else if no > most_no {
                    self.state = State::Idle {
                        next: at + self.config.retry + self.wait(),
                    };
                }
            }
            State::Idle { .. } => {}
        }
        out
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

    /// Whether a voter's reply to a renewal means the holder must stop at
    /// once: the voter knows a state version newer than the holder's own,
    /// so the holder's state is behind. Every other refusal counts against
    /// the round, and the holder stops at its deadline if no majority
    /// renews. A newer token in a refusal is no reason to stop: a rival that
    /// left it at one voter may never have won, and one that won a majority
    /// did so only after the holder's deadline, since every majority shares
    /// a voter with the majority that last renewed the holder, and that
    /// voter's promise outlasts the deadline.
    fn is_behind(&self, reply: &LeaseReply) -> bool {
        matches!(
            reply,
            LeaseReply::Refused {
                refusal: Refusal::Behind { version },
                ..
            } if *version > self.version
        )
    }

    /// Handles a message from another candidate.
    pub fn handle_peer(&mut self, from: WorkerId, msg: PeerMessage, now: Instant) -> Vec<Output> {
        let mut out = self.observe_clock(now);
        out.extend(self.expire(now.at));
        match msg {
            PeerMessage::Back { rank, version } => {
                if from != self.id
                    && rank < self.rank
                    && version >= self.version
                    && self.holding(now).is_some()
                {
                    out.extend(self.hand_over(from, now));
                }
            }
            PeerMessage::TakeOver { token } => {
                self.highest = self.highest.max(token);
                if matches!(self.state, State::Idle { .. }) {
                    out.extend(self.start_attempt(now.at));
                }
            }
        }
        out
    }

    fn give_up(&mut self, successor: Option<WorkerId>, now: Instant) -> Vec<Output> {
        let mut out = self.observe_clock(now);
        out.extend(self.expire(now.at));
        let State::Holding { token, .. } = self.state else {
            return out;
        };
        let round = self.round(now.at);
        let request = LeaseRequest::Release {
            round: round.id,
            token,
            successor,
        };
        self.state = State::Releasing {
            round,
            token,
            successor,
        };
        let reason = match successor {
            Some(successor) => StopReason::HandingOver { successor },
            None => StopReason::Released,
        };
        out.push(Output::Event(LeaseEvent::Stopped { token, reason }));
        out.extend(self.to_all(request));
        out
    }

    /// Stops acting and releases the lease, so the next candidate need not
    /// wait for it to expire. Does nothing unless holding.
    pub fn release(&mut self, now: Instant) -> Vec<Output> {
        self.give_up(None, now)
    }

    /// Stops acting and reserves the lease for `successor`, which is told
    /// to ask once a majority has reserved it. Does nothing unless holding.
    pub fn hand_over(&mut self, successor: WorkerId, now: Instant) -> Vec<Output> {
        self.give_up(Some(successor), now)
    }
}

// ---------------------------------------------------------------------------
// Sink fence
// ---------------------------------------------------------------------------

/// Why a [`SinkFence`] refused an effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const L: u64 = 1_000;
    const M: u64 = 100;

    fn config() -> LeaseConfig {
        LeaseConfig::new([1, 2, 3], L, M)
            .unwrap()
            .with_step(100)
            .with_renew_every(300)
            .unwrap()
            .with_retry(500)
            .with_resend(50)
    }

    fn at(t: u64) -> Instant {
        Instant::new(0, t)
    }

    /// Three voters (1, 2, 3) and some candidates. Every message is
    /// delivered at once, except to voters that are down.
    struct World {
        voters: BTreeMap<WorkerId, (LeaseVoter, BootId)>,
        down: BTreeSet<WorkerId>,
        cands: BTreeMap<WorkerId, LeaseCandidate>,
        events: Vec<(WorkerId, LeaseEvent)>,
    }

    impl World {
        fn new(cands: &[(WorkerId, u32)]) -> Self {
            Self {
                voters: [1, 2, 3]
                    .into_iter()
                    .map(|v| (v, (LeaseVoter::new(L, at(0)), 0)))
                    .collect(),
                down: BTreeSet::new(),
                cands: cands
                    .iter()
                    .map(|&(id, rank)| (id, LeaseCandidate::new(id, config(), rank, 1, at(0))))
                    .collect(),
                events: Vec::new(),
            }
        }

        /// Delivers everything `from` asked for, and what follows from it.
        fn run(&mut self, from: WorkerId, out: Vec<Output>, now: u64) {
            let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
            while !queue.is_empty() {
                let (from, o) = queue.remove(0);
                let (by, next) = match o {
                    Output::Request(v, req) => {
                        if self.down.contains(&v) {
                            continue;
                        }
                        let (voter, boot) = self.voters.get_mut(&v).unwrap();
                        let reply = voter.handle(from, req, Instant::new(*boot, now));
                        let c = self.cands.get_mut(&from).unwrap();
                        (from, c.handle(v, reply, at(now)))
                    }
                    Output::Peer(to, msg) => match self.cands.get_mut(&to) {
                        Some(c) => (to, c.handle_peer(from, msg, at(now))),
                        None => continue,
                    },
                    Output::Event(e) => {
                        self.events.push((from, e));
                        continue;
                    }
                };
                queue.extend(next.into_iter().map(|o| (by, o)));
            }
        }

        fn tick(&mut self, id: WorkerId, now: u64) {
            let out = self.cands.get_mut(&id).unwrap().tick(at(now));
            self.run(id, out, now);
        }

        /// Ticks every candidate at every multiple of 10 in `from..to`.
        fn advance(&mut self, from: u64, to: u64) {
            for now in (from..to).step_by(10) {
                let ids: Vec<_> = self.cands.keys().copied().collect();
                for id in ids {
                    self.tick(id, now);
                }
            }
        }

        fn holders(&self, now: u64) -> Vec<(WorkerId, Stamp)> {
            self.cands
                .iter()
                .filter_map(|(&id, c)| Some((id, c.holding(at(now))?)))
                .collect()
        }

        fn take_events(&mut self) -> Vec<(WorkerId, LeaseEvent)> {
            std::mem::take(&mut self.events)
        }
    }

    fn r(seq: u64) -> RoundId {
        RoundId {
            incarnation: 0,
            seq,
        }
    }

    fn token(epoch: u64, sequence: u64) -> Stamp {
        Stamp { epoch, sequence }
    }

    #[test]
    fn config_checks_timing() {
        assert_eq!(
            LeaseConfig::new(Vec::<WorkerId>::new(), L, M),
            Err(Error::NoVoters)
        );
        assert!(matches!(
            LeaseConfig::new([1], L, 0),
            Err(Error::LeaseTiming { .. })
        ));
        assert!(matches!(
            LeaseConfig::new([1], L, L),
            Err(Error::LeaseTiming { .. })
        ));
        assert!(matches!(
            LeaseConfig::new([1], L, M).unwrap().with_renew_every(900),
            Err(Error::LeaseTiming { .. })
        ));
        let c = LeaseConfig::new([3, 1, 2, 1], 1_000, 50).unwrap();
        assert_eq!(c.voters(), &[1, 2, 3]);
        assert_eq!(c.quorum(), 2);
        assert_eq!(c.hold(), 950);
        // 50 / 1950 = 2.564...%
        assert_eq!(c.max_drift_ppm(), 25_641);
    }

    #[test]
    fn succession_ranks_every_member_the_same_way() {
        let salt = ClusterSalt::derive(b"test");
        let view = View::new(1, [10, 20, 30, 40]);
        let order = succession(&salt, &view, b"leader");
        assert_eq!(order.len(), 4);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![10, 20, 30, 40]);
        assert_eq!(order, succession(&salt, &view, b"leader"));
        assert_ne!(
            (0..8)
                .map(|i| succession(&salt, &view, &[i])[0])
                .collect::<BTreeSet<_>>()
                .len(),
            1,
            "different leases prefer different members"
        );
    }

    #[test]
    fn a_candidate_waits_its_rank_times_the_step() {
        let mut c = LeaseCandidate::new(7, config(), 2, 1, at(1_000));
        assert!(c.tick(at(1_199)).is_empty());
        assert_eq!(c.next_wake(), at(1_200));
        let out = c.tick(at(1_200));
        assert_eq!(out.len(), 3);
        assert!(
            out.iter()
                .all(|o| matches!(o, Output::Request(_, LeaseRequest::PreVote { .. })))
        );
    }

    #[test]
    fn the_preferred_candidate_wins_without_a_race() {
        let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
        w.advance(0, 300);
        assert_eq!(w.holders(300), vec![(10, token(1, 1))]);
        // The others asked later, were refused, and hold nothing.
        let acquired: Vec<_> = w
            .take_events()
            .into_iter()
            .filter(|(_, e)| matches!(e, LeaseEvent::Acquired { .. }))
            .collect();
        assert_eq!(acquired.len(), 1);
    }

    #[test]
    fn the_deadline_counts_from_the_start_of_the_round() {
        let mut c = LeaseCandidate::new(10, config(), 0, 1, at(0));
        let mut voters: Vec<LeaseVoter> = (0..3).map(|_| LeaseVoter::new(L, at(0))).collect();
        // Pre-vote at 0, answered at 5; grant sent at 5, answered at 40.
        let prevotes = c.tick(at(0));
        let mut grants = Vec::new();
        for (i, o) in prevotes.into_iter().enumerate() {
            let Output::Request(v, req) = o else { panic!() };
            let reply = voters[i].handle(10, req, at(5));
            grants.extend(c.handle(v, reply, at(5)));
        }
        let mut events = Vec::new();
        for (i, o) in grants.into_iter().enumerate() {
            let Output::Request(v, req) = o else { panic!() };
            let reply = voters[i].handle(10, req, at(40));
            events.extend(c.handle(v, reply, at(40)));
        }
        assert!(events.contains(&Output::Event(LeaseEvent::Acquired {
            token: token(1, 1),
            deadline: at(5 + L - M),
        })));
        // Renewal starts at 305 and is answered at 390: the deadline is
        // 305 + lease − margin, not 390 + ...
        let renews = c.tick(at(305));
        assert_eq!(renews.len(), 3);
        let mut events = Vec::new();
        for (i, o) in renews.into_iter().enumerate() {
            let Output::Request(v, req) = o else { panic!() };
            let reply = voters[i].handle(10, req, at(390));
            events.extend(c.handle(v, reply, at(390)));
        }
        assert!(events.contains(&Output::Event(LeaseEvent::Renewed {
            token: token(1, 1),
            deadline: at(305 + L - M),
        })));
        assert_eq!(c.deadline(), Some(at(305 + L - M)));
    }

    #[test]
    fn the_holder_stops_at_its_deadline_without_renewals() {
        let mut w = World::new(&[(10, 0)]);
        w.advance(0, 20);
        assert_eq!(w.holders(20).len(), 1);
        let deadline = w.cands[&10].deadline().unwrap().at;
        assert_eq!(deadline, L - M);
        w.down.extend([1, 2, 3]);
        w.advance(20, deadline);
        assert_eq!(w.holders(deadline - 1).len(), 1);
        assert!(w.holders(deadline).is_empty());
        w.tick(10, deadline);
        assert!(w.take_events().contains(&(
            10,
            LeaseEvent::Stopped {
                token: token(1, 1),
                reason: StopReason::Expired
            }
        )));
    }

    #[test]
    fn a_voter_grants_another_candidate_only_after_the_promise_expires() {
        let mut v = LeaseVoter::new(L, at(0));
        let granted = v.handle(
            10,
            LeaseRequest::Grant {
                round: r(1),
                token: token(1, 1),
                version: 0,
            },
            at(0),
        );
        assert_eq!(
            granted,
            LeaseReply::Granted {
                round: r(1),
                token: token(1, 1)
            }
        );
        let grant = |t| LeaseRequest::Grant {
            round: r(2),
            token: t,
            version: 0,
        };
        assert_eq!(
            v.handle(20, grant(token(1, 2)), at(L - 1)),
            LeaseReply::Refused {
                round: r(2),
                refusal: Refusal::Held { holder: 10 },
                highest: token(1, 1)
            }
        );
        // Expired: a newer token is granted, an equal or older one is not.
        assert!(matches!(
            v.handle(20, grant(token(1, 1)), at(L)),
            LeaseReply::Refused {
                refusal: Refusal::Stale,
                ..
            }
        ));
        assert!(matches!(
            v.handle(20, grant(token(0, 9)), at(L)),
            LeaseReply::Refused {
                refusal: Refusal::Stale,
                ..
            }
        ));
        assert!(matches!(
            v.handle(20, grant(token(1, 2)), at(L)),
            LeaseReply::Granted { .. }
        ));
        assert_eq!(v.durable().highest, token(1, 2));
        assert_eq!(v.promised(at(L)), Some(20));
        // The old holder can no longer renew or release.
        assert!(matches!(
            v.handle(
                10,
                LeaseRequest::Renew {
                    round: r(3),
                    token: token(1, 1),
                    version: 0
                },
                at(L + 1)
            ),
            LeaseReply::Refused {
                refusal: Refusal::Superseded,
                ..
            }
        ));
    }

    #[test]
    fn a_pre_vote_records_nothing() {
        let mut v = LeaseVoter::new(L, at(0));
        v.handle(
            10,
            LeaseRequest::Grant {
                round: r(1),
                token: token(1, 4),
                version: 3,
            },
            at(0),
        );
        for (from, version, now) in [(10, 3, 5), (20, 3, 5), (20, 1, 5), (20, 9, 2_000)] {
            let before = v.clone();
            let reply = v.handle(
                from,
                LeaseRequest::PreVote {
                    round: r(9),
                    version,
                },
                at(now),
            );
            assert_eq!(v, before, "pre-vote from {from} at {now} changed the voter");
            assert!(matches!(reply, LeaseReply::PreVote { highest, .. } if highest == token(1, 4)));
        }
        // And the answers say what a grant would get.
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::PreVote {
                    round: r(9),
                    version: 3
                },
                at(5)
            ),
            LeaseReply::PreVote {
                refusal: Some(Refusal::Held { holder: 10 }),
                ..
            }
        ));
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::PreVote {
                    round: r(9),
                    version: 3
                },
                at(L)
            ),
            LeaseReply::PreVote { refusal: None, .. }
        ));
    }

    #[test]
    fn a_restarted_voter_refuses_grants_for_one_lease_period() {
        let mut v = LeaseVoter::new(L, at(0));
        v.handle(
            10,
            LeaseRequest::Grant {
                round: r(1),
                token: token(1, 1),
                version: 0,
            },
            at(0),
        );
        // The process restarts: a new boot, with only the durable state.
        let durable = v.durable();
        let mut v = LeaseVoter::recover(L, durable, Instant::new(1, 50));
        assert!(v.is_quiet(Instant::new(1, 50 + L - 1)));
        let grant = LeaseRequest::Grant {
            round: r(2),
            token: token(1, 2),
            version: 0,
        };
        assert!(matches!(
            v.handle(20, grant.clone(), Instant::new(1, 50 + L - 1)),
            LeaseReply::Refused {
                refusal: Refusal::Restarting,
                ..
            }
        ));
        // The holder of record may still renew: that promises nothing new.
        assert!(matches!(
            v.handle(
                10,
                LeaseRequest::Renew {
                    round: r(3),
                    token: token(1, 1),
                    version: 0
                },
                Instant::new(1, 60)
            ),
            LeaseReply::Granted { .. }
        ));
        // After one lease period, grants are possible again (once the
        // renewed promise has expired too).
        assert!(!v.is_quiet(Instant::new(1, 50 + L)));
        assert!(matches!(
            v.handle(20, grant, Instant::new(1, 60 + L)),
            LeaseReply::Granted { .. }
        ));

        // A voter that sees a new boot on its clock restarts by itself.
        let mut v = LeaseVoter::new(L, at(0));
        let reply = v.handle(
            20,
            LeaseRequest::PreVote {
                round: r(1),
                version: 0,
            },
            Instant::new(7, 0),
        );
        assert!(matches!(
            reply,
            LeaseReply::PreVote {
                refusal: Some(Refusal::Restarting),
                ..
            }
        ));
        assert!(v.is_quiet(Instant::new(7, L - 1)));
    }

    #[test]
    fn a_voter_refuses_a_candidate_whose_state_is_behind() {
        let mut v = LeaseVoter::new(L, at(0));
        v.handle(
            10,
            LeaseRequest::Grant {
                round: r(1),
                token: token(1, 1),
                version: 5,
            },
            at(0),
        );
        assert_eq!(v.durable().version, 5);
        let behind = Refusal::Behind { version: 5 };
        assert!(matches!(
            v.handle(20, LeaseRequest::PreVote { round: r(2), version: 4 }, at(L)),
            LeaseReply::PreVote { refusal: Some(r), .. } if r == behind
        ));
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::Grant {
                    round: r(2),
                    token: token(1, 2),
                    version: 4
                },
                at(L)
            ),
            LeaseReply::Refused { refusal, .. } if refusal == behind
        ));
        v.observe_version(8);
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::Grant {
                    round: r(2),
                    token: token(1, 2),
                    version: 5
                },
                at(L)
            ),
            LeaseReply::Refused {
                refusal: Refusal::Behind { version: 8 },
                ..
            }
        ));
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::Grant {
                    round: r(2),
                    token: token(1, 2),
                    version: 8
                },
                at(L)
            ),
            LeaseReply::Granted { .. }
        ));
    }

    #[test]
    fn a_behind_candidate_never_acquires() {
        let mut w = World::new(&[(10, 0), (20, 1)]);
        w.cands.get_mut(&10).unwrap().set_version(4);
        w.advance(0, 20);
        assert_eq!(w.holders(20), vec![(10, token(1, 1))]);
        // 10 releases; 20 is behind version 4 and is refused.
        let out = w.cands.get_mut(&10).unwrap().release(at(20));
        w.run(10, out, 20);
        w.cands.get_mut(&10).unwrap().set_version(4);
        w.down.clear();
        // Keep 10 from trying again: remove it.
        w.cands.remove(&10);
        w.advance(20, 3_000);
        assert!(w.holders(3_000).is_empty());
        w.cands.get_mut(&20).unwrap().set_version(4);
        w.advance(3_000, 4_000);
        assert_eq!(w.holders(4_000).len(), 1);
        assert_eq!(w.holders(4_000)[0].0, 20);
    }

    #[test]
    fn tokens_grow_strictly_from_grant_to_grant() {
        let mut w = World::new(&[(10, 0), (20, 1)]);
        let mut tokens = Vec::new();
        let mut now = 0;
        for i in 0..6 {
            w.advance(now, now + 2_000);
            now += 2_000;
            let holders = w.holders(now);
            assert_eq!(holders.len(), 1, "round {i}");
            let (who, t) = holders[0];
            tokens.push(t);
            let out = w.cands.get_mut(&who).unwrap().release(at(now));
            w.run(who, out, now);
        }
        assert!(tokens.windows(2).all(|p| p[0] < p[1]), "{tokens:?}");
        assert!(tokens.iter().all(|t| t.epoch == 1));
    }

    #[test]
    fn release_lets_the_next_candidate_in_at_once() {
        let mut w = World::new(&[(10, 0), (20, 1)]);
        w.advance(0, 20);
        assert_eq!(w.holders(20)[0].0, 10);
        let out = w.cands.get_mut(&10).unwrap().release(at(20));
        assert!(
            w.cands[&10].holding(at(20)).is_none(),
            "stops before asking"
        );
        w.run(10, out, 20);
        // 20 asks at its next attempt; no voter waits for 10's lease.
        let next = w.cands[&20].next_wake().at;
        assert!(next < L, "20 tries again at {next}");
        w.cands.remove(&10);
        w.advance(20, next + 10);
        assert_eq!(w.holders(next + 10)[0].0, 20);
    }

    #[test]
    fn a_planned_handover_has_no_gap_and_no_overlap() {
        let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
        w.advance(0, 100);
        let (_, old) = w.holders(100)[0];
        w.take_events();
        let out = w.cands.get_mut(&10).unwrap().hand_over(30, at(100));
        assert!(
            w.cands[&10].holding(at(100)).is_none(),
            "the holder stops first"
        );
        // A third candidate is refused while the lease is reserved.
        let mut v = w.voters[&1].0.clone();
        w.run(10, out, 100);
        let events = w.take_events();
        assert!(events.contains(&(
            10,
            LeaseEvent::Stopped {
                token: old,
                reason: StopReason::HandingOver { successor: 30 }
            }
        )));
        assert!(events.contains(&(
            10,
            LeaseEvent::HandedOver {
                token: old,
                successor: 30
            }
        )));
        // The successor acquired in the same instant: no gap.
        let holders = w.holders(100);
        assert_eq!(holders.len(), 1);
        assert_eq!(holders[0].0, 30);
        assert!(holders[0].1 > old);
        // On a voter that has reserved but not yet granted, others are refused.
        v.handle(
            10,
            LeaseRequest::Release {
                round: r(50),
                token: old,
                successor: Some(30),
            },
            at(100),
        );
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::PreVote {
                    round: r(1),
                    version: 0
                },
                at(101)
            ),
            LeaseReply::PreVote {
                refusal: Some(Refusal::Reserved { successor: 30 }),
                ..
            }
        ));
        assert!(matches!(
            v.handle(
                30,
                LeaseRequest::PreVote {
                    round: r(1),
                    version: 0
                },
                at(101)
            ),
            LeaseReply::PreVote { refusal: None, .. }
        ));
    }

    #[test]
    fn a_holder_yields_to_an_earlier_candidate_that_is_back() {
        let mut w = World::new(&[(20, 1), (30, 2)]);
        w.advance(0, 300);
        assert_eq!(w.holders(300)[0].0, 20);
        // The preferred member comes back.
        w.cands
            .insert(10, LeaseCandidate::new(10, config(), 0, 1, at(300)));
        w.take_events();
        w.advance(300, 400);
        let events = w.take_events();
        assert!(events.iter().any(|(id, e)| *id == 20
            && matches!(
                e,
                LeaseEvent::Stopped {
                    reason: StopReason::HandingOver { successor: 10 },
                    ..
                }
            )));
        assert_eq!(w.holders(400)[0].0, 10);
        // A later candidate coming back does not take it.
        w.cands.remove(&30);
        w.cands
            .insert(30, LeaseCandidate::new(30, config(), 2, 1, at(400)));
        w.advance(400, 2_000);
        assert_eq!(w.holders(2_000)[0].0, 10);
    }

    #[test]
    fn a_rival_that_never_won_does_not_stop_the_holder() {
        let mut w = World::new(&[(10, 0)]);
        w.advance(0, 20);
        let (_, t) = w.holders(20)[0];
        // The holder's renewals miss voter 3 for longer than a lease, so its
        // promise runs out; a rival's attempt then gets voter 3 alone to
        // vote for a newer token, and fails.
        w.down.insert(3);
        w.advance(20, 1_100);
        let rival = token(t.epoch, t.sequence + 1);
        let grant = LeaseRequest::Grant {
            round: r(1),
            token: rival,
            version: 0,
        };
        let v3 = &mut w.voters.get_mut(&3).unwrap().0;
        assert!(matches!(
            v3.handle(11, grant, at(1_100)),
            LeaseReply::Granted { .. }
        ));
        // Voter 3 refuses every renewal now, with a newer token than the
        // holder's; voters 1 and 2 keep renewing, and the holder keeps the
        // lease.
        w.down.clear();
        w.take_events();
        w.advance(1_100, 4_000);
        assert_eq!(w.holders(4_000), vec![(10, t)]);
        let events = w.take_events();
        assert!(
            !events
                .iter()
                .any(|(_, e)| matches!(e, LeaseEvent::Stopped { .. })),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|(_, e)| matches!(e, LeaseEvent::Renewed { .. }))
        );
        let d = w.voters[&3].0.durable();
        assert_eq!((d.highest, d.holder), (rival, Some(11)));

        // Once a majority refuses, the holder stops at its deadline, not
        // before and not after.
        let deadline = w.cands[&10].deadline().unwrap().at;
        w.down.insert(2);
        w.advance(4_000, deadline);
        assert_eq!(w.holders(deadline - 1), vec![(10, t)]);
        w.advance(deadline, deadline + 20);
        assert!(w.holders(deadline).is_empty());
        assert!(w.take_events().contains(&(
            10,
            LeaseEvent::Stopped {
                token: t,
                reason: StopReason::Expired
            }
        )));
    }

    #[test]
    fn a_holder_ignores_a_refusal_of_its_own_older_renewal() {
        let mut w = World::new(&[(10, 0)]);
        w.cands.get_mut(&10).unwrap().set_version(22);
        w.advance(0, 20);
        let (_, t) = w.holders(20)[0];
        w.take_events();
        let c = w.cands.get_mut(&10).unwrap();
        // A renewal round starts with version 22, and the holder's version
        // rises to 23 before any voter answers; the resend carries 23.
        let first = c.tick(at(300));
        assert_eq!(first.len(), 3);
        c.set_version(23);
        let resend = c.tick(at(350));
        assert_eq!(resend.len(), 3);
        let request = |out: &[Output], to: WorkerId| {
            out.iter()
                .find_map(|o| match o {
                    Output::Request(v, req) if *v == to => Some(req.clone()),
                    _ => None,
                })
                .unwrap()
        };
        // At voter 1 the resend overtakes the first copy, which is then
        // refused as behind version 23, and that refusal reaches the holder
        // first.
        let v1 = &mut w.voters.get_mut(&1).unwrap().0;
        let granted = v1.handle(10, request(&resend, 1), at(360));
        let refused = v1.handle(10, request(&first, 1), at(361));
        assert!(matches!(
            refused,
            LeaseReply::Refused {
                refusal: Refusal::Behind { version: 23 },
                ..
            }
        ));
        let c = w.cands.get_mut(&10).unwrap();
        assert!(c.handle(1, refused, at(362)).is_empty());
        assert_eq!(c.holding(at(362)), Some(t));
        assert!(c.handle(1, granted, at(363)).is_empty());
        let v2 = &mut w.voters.get_mut(&2).unwrap().0;
        let reply = v2.handle(10, request(&resend, 2), at(364));
        let c = w.cands.get_mut(&10).unwrap();
        assert!(matches!(
            c.handle(2, reply, at(365))[..],
            [Output::Event(LeaseEvent::Renewed { token, .. })] if token == t
        ));

        // A voter that knows a newer version than the holder's own stops it
        // at once: the holder's state is behind.
        let v3 = &mut w.voters.get_mut(&3).unwrap().0;
        v3.observe_version(24);
        let reply = v3.handle(10, request(&resend, 3), at(366));
        let c = w.cands.get_mut(&10).unwrap();
        let next = c.tick(at(650));
        assert_eq!(next.len(), 3);
        let LeaseReply::Refused {
            refusal, highest, ..
        } = reply
        else {
            panic!("{reply:?}")
        };
        assert_eq!(refusal, Refusal::Behind { version: 24 });
        let round = request(&next, 3).round();
        let out = c.handle(
            3,
            LeaseReply::Refused {
                round,
                refusal,
                highest,
            },
            at(651),
        );
        assert_eq!(
            out,
            vec![Output::Event(LeaseEvent::Stopped {
                token: t,
                reason: StopReason::Behind
            })]
        );
        assert_eq!(c.holding(at(651)), None);
    }

    #[test]
    fn a_voter_that_missed_the_grant_takes_the_renewal_as_the_grant() {
        let mut w = World::new(&[(10, 0)]);
        w.down.insert(3);
        w.advance(0, 20);
        let (_, t) = w.holders(20)[0];
        assert_eq!(w.voters[&3].0.durable().highest, Stamp::default());
        // Voter 3 is reachable again before the first renewal.
        w.down.clear();
        w.take_events();
        w.advance(20, 2_000);
        assert_eq!(w.holders(2_000), vec![(10, t)]);
        assert!(
            !w.take_events()
                .iter()
                .any(|(_, e)| matches!(e, LeaseEvent::Stopped { .. })),
            "the holder kept the lease"
        );
        let d = w.voters[&3].0.durable();
        assert_eq!((d.highest, d.holder), (t, Some(10)));

        // A renewal is not a grant where the voter's own check fails: a
        // live promise to another member.
        let mut v = LeaseVoter::new(L, at(0));
        let grant = |round, token| LeaseRequest::Grant {
            round,
            token,
            version: 0,
        };
        v.handle(20, grant(r(1), token(1, 1)), at(0));
        let renew = LeaseRequest::Renew {
            round: r(2),
            token: token(1, 2),
            version: 0,
        };
        assert!(matches!(
            v.handle(10, renew.clone(), at(10)),
            LeaseReply::Refused {
                refusal: Refusal::Held { holder: 20 },
                ..
            }
        ));
        assert!(matches!(
            v.handle(10, renew, at(L)),
            LeaseReply::Granted { .. }
        ));
        // Nor is one under a token that is not newer than the voter's.
        assert!(matches!(
            v.handle(
                20,
                LeaseRequest::Renew {
                    round: r(3),
                    token: token(1, 1),
                    version: 0
                },
                at(L)
            ),
            LeaseReply::Refused {
                refusal: Refusal::Superseded,
                ..
            }
        ));
    }

    #[test]
    fn a_holder_keeps_the_lease_when_a_voter_that_missed_the_grant_refuses() {
        let mut w = World::new(&[(10, 0)]);
        w.down.insert(3);
        w.advance(0, 20);
        let (_, t) = w.holders(20)[0];
        // Voter 3 restarts without the grant, and refuses to promise
        // anything for one lease period: the holder renews with 1 and 2.
        w.voters.get_mut(&3).unwrap().0 =
            LeaseVoter::recover(L, VoterDurable::default(), Instant::new(1, 20));
        w.voters.get_mut(&3).unwrap().1 = 1;
        w.down.clear();
        w.take_events();
        w.advance(20, 3_000);
        assert_eq!(w.holders(3_000), vec![(10, t)]);
        assert!(
            !w.take_events()
                .iter()
                .any(|(_, e)| matches!(e, LeaseEvent::Stopped { .. }))
        );

        // A voter outside the majority voted for the same token in a rival's
        // attempt, which failed: it refuses every renewal, and the holder
        // keeps the lease with the others.
        let mut w = World::new(&[(10, 0)]);
        w.down.insert(3);
        w.advance(0, 20);
        let (_, t) = w.holders(20)[0];
        let v3 = &mut w.voters.get_mut(&3).unwrap().0;
        let grant = LeaseRequest::Grant {
            round: r(1),
            token: t,
            version: 0,
        };
        assert!(matches!(
            v3.handle(11, grant, at(20)),
            LeaseReply::Granted { .. }
        ));
        let release = LeaseRequest::Release {
            round: r(2),
            token: t,
            successor: None,
        };
        v3.handle(11, release, at(20));
        w.down.clear();
        w.take_events();
        w.advance(20, 3_000);
        assert_eq!(w.holders(3_000), vec![(10, t)]);
        assert!(
            !w.take_events()
                .iter()
                .any(|(_, e)| matches!(e, LeaseEvent::Stopped { .. }))
        );
    }

    #[test]
    fn a_minority_of_voters_is_not_enough() {
        let mut w = World::new(&[(10, 0)]);
        w.down.extend([2, 3]);
        w.advance(0, 5_000);
        assert!(w.holders(5_000).is_empty());
        w.down.remove(&3);
        w.advance(5_000, 7_000);
        assert_eq!(w.holders(7_000).len(), 1);
    }

    #[test]
    fn a_candidate_ignores_foreign_and_repeated_replies() {
        let mut c = LeaseCandidate::new(10, config(), 0, 1, at(0));
        let out = c.tick(at(0));
        let Output::Request(_, LeaseRequest::PreVote { round, .. }) = out[0] else {
            panic!()
        };
        let yes = |round| LeaseReply::PreVote {
            round,
            refusal: None,
            highest: Stamp::default(),
        };
        assert!(c.handle(99, yes(round), at(1)).is_empty(), "not a voter");
        assert!(
            c.handle(
                1,
                yes(RoundId {
                    seq: round.seq + 7,
                    ..round
                }),
                at(1)
            )
            .is_empty(),
            "other round"
        );
        assert!(c.handle(1, yes(round), at(1)).is_empty());
        assert!(c.handle(1, yes(round), at(1)).is_empty(), "repeated");
        let grants = c.handle(2, yes(round), at(1));
        assert_eq!(grants.len(), 3);
    }

    #[test]
    fn unanswered_requests_are_resent() {
        let mut c = LeaseCandidate::new(10, config(), 0, 1, at(0));
        assert_eq!(c.tick(at(0)).len(), 3);
        assert!(c.tick(at(49)).is_empty());
        let LeaseRequest::PreVote { round, .. } = (match &c.tick(at(50))[..] {
            [
                Output::Request(1, r),
                Output::Request(2, _),
                Output::Request(3, _),
            ] => r.clone(),
            other => panic!("{other:?}"),
        }) else {
            panic!()
        };
        c.handle(
            2,
            LeaseReply::PreVote {
                round,
                refusal: None,
                highest: Stamp::default(),
            },
            at(60),
        );
        let again = c.tick(at(100));
        assert_eq!(again.len(), 2, "voter 2 answered");
    }

    #[test]
    fn a_restarted_candidate_holds_nothing() {
        let mut w = World::new(&[(10, 0)]);
        w.advance(0, 20);
        let c = w.cands.get_mut(&10).unwrap();
        assert!(c.holding(at(20)).is_some());
        assert!(c.holding(Instant::new(1, 20)).is_none());
        let out = c.tick(Instant::new(1, 0));
        assert!(matches!(
            out[0],
            Output::Event(LeaseEvent::Stopped {
                reason: StopReason::Expired,
                ..
            })
        ));
        // It starts over, asking at its rank's time on the new clock.
        assert!(
            out[1..]
                .iter()
                .all(|o| matches!(o, Output::Request(_, LeaseRequest::PreVote { .. })))
        );
    }

    #[test]
    fn the_sink_takes_each_effect_once_and_fences_old_tokens() {
        let mut sink = SinkFence::new();
        assert_eq!(sink.accept(token(1, 1), "a"), Ok(()));
        assert_eq!(sink.accept(token(1, 1), "a"), Err(SinkRefusal::Duplicate));
        assert_eq!(sink.accept(token(1, 1), "b"), Ok(()));
        // A new holder takes over; it redoes "c", which the old one never
        // got answered.
        assert_eq!(sink.accept(token(1, 2), "c"), Ok(()));
        assert_eq!(
            sink.accept(token(1, 1), "d"),
            Err(SinkRefusal::Stale {
                newest: token(1, 2)
            })
        );
        assert_eq!(sink.accept(token(1, 2), "c"), Err(SinkRefusal::Duplicate));
        assert_eq!(
            sink.accept(token(1, 1), "a"),
            Err(SinkRefusal::Stale {
                newest: token(1, 2)
            })
        );
        assert_eq!(sink.newest(), Some(token(1, 2)));
        assert_eq!(sink.len(), 3);
    }

    mod voter_properties {
        use proptest::prelude::*;

        use super::*;

        #[derive(Clone, Debug)]
        enum Step {
            PreVote {
                from: WorkerId,
                version: u64,
            },
            Grant {
                from: WorkerId,
                seq: u64,
                version: u64,
            },
            Renew {
                from: WorkerId,
                seq: u64,
                version: u64,
            },
            Release {
                from: WorkerId,
                seq: u64,
                successor: Option<WorkerId>,
            },
            Wait(u64),
            Restart,
        }

        fn step() -> impl Strategy<Value = Step> {
            let from = 1u64..4;
            prop_oneof![
                (from.clone(), 0u64..4).prop_map(|(from, version)| Step::PreVote { from, version }),
                (from.clone(), 0u64..8, 0u64..4).prop_map(|(from, seq, version)| Step::Grant {
                    from,
                    seq,
                    version
                }),
                (from.clone(), 0u64..8, 0u64..4).prop_map(|(from, seq, version)| Step::Renew {
                    from,
                    seq,
                    version
                }),
                (from, 0u64..8, prop::option::of(1u64..4)).prop_map(|(from, seq, successor)| {
                    Step::Release {
                        from,
                        seq,
                        successor,
                    }
                }),
                (0u64..700).prop_map(Step::Wait),
                Just(Step::Restart),
            ]
        }

        proptest! {
            /// Whatever the requests, restarts and waits, a voter never
            /// promises the lease to a member while its promise to another
            /// is live, never lowers its token or version, and changes
            /// nothing on a pre-vote.
            #[test]
            fn a_voter_never_promises_two_members_at_once(
                steps in prop::collection::vec(step(), 1..200)
            ) {
                let mut now = 0u64;
                let mut boot = 0;
                let mut v = LeaseVoter::new(L, Instant::new(boot, now));
                // The model: who holds a live promise, and until when.
                let mut promise: Option<(WorkerId, Stamp, u64)> = None;
                for s in steps {
                    let before = v.clone();
                    let t = Instant::new(boot, now);
                    let reply = match s {
                        Step::Wait(d) => {
                            now += d;
                            continue;
                        }
                        Step::Restart => {
                            boot += 1;
                            v = LeaseVoter::recover(L, v.durable(), Instant::new(boot, now));
                            continue;
                        }
                        Step::PreVote { from, version } => {
                            let r = v.handle(from, LeaseRequest::PreVote { round: r(1), version }, t);
                            prop_assert_eq!(&v, &before);
                            r
                        }
                        Step::Grant { from, seq, version } => v.handle(
                            from,
                            LeaseRequest::Grant { round: r(1), token: token(1, seq), version },
                            t,
                        ),
                        Step::Renew { from, seq, version } => v.handle(
                            from,
                            LeaseRequest::Renew { round: r(1), token: token(1, seq), version },
                            t,
                        ),
                        Step::Release { from, seq, successor } => v.handle(
                            from,
                            LeaseRequest::Release { round: r(1), token: token(1, seq), successor },
                            t,
                        ),
                    };
                    prop_assert!(v.durable().highest >= before.durable().highest);
                    prop_assert!(v.durable().version >= before.durable().version);
                    let from = match s {
                        Step::Grant { from, .. }
                        | Step::Renew { from, .. }
                        | Step::Release { from, .. } => from,
                        _ => continue,
                    };
                    match reply {
                        LeaseReply::Granted { token: tk, .. } => {
                            if let Some((h, _, until)) = promise {
                                prop_assert!(
                                    h == from || now >= until,
                                    "promised {} while {} holds until {}", from, h, until
                                );
                            }
                            promise = Some((from, tk, now + L));
                        }
                        LeaseReply::Released { .. } => {
                            if let Some((h, tk, _)) = promise
                                && h == from
                                && Some(tk) == match s {
                                    Step::Release { seq, .. } => Some(token(1, seq)),
                                    _ => None,
                                }
                            {
                                promise = None;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
