//! Leaderless membership: who is in the deployment, without a coordinator.
//!
//! Every worker runs one [`Membership`]. Together they keep a member list by
//! gossip, with probes and suspicions. No member has a special role, and
//! **time decides nothing**: every rule counts rounds of the member's own
//! loop or messages from other members.
//!
//! - **Rounds and heartbeats.** The caller calls [`Membership::tick`] once
//!   per round of its own loop, at a pace of its choosing. A tick carries no
//!   value. Every round, a member raises its **heartbeat** by one, and it
//!   puts its heartbeat on every message it sends. A message whose
//!   heartbeat is above the last one heard from its sender is a **fresh
//!   heartbeat**: evidence that the sender made progress. A member measures
//!   how long anything took in its own rounds in which others made such
//!   progress, never in seconds.
//! - **Rank probes.** Each round a member pings one other member, taken
//!   from a shuffled round-robin list. If no ack arrives before its next
//!   round (or within the rounds learned for the target's cluster), it asks
//!   `k` helpers to ping the target for it (`PingReq`). A helper forwards
//!   the ack, or answers with a nack once a full round of its own passed
//!   without one. The target **misses** the probe only when `controls` of
//!   the helpers answered and it did not: its answer ranks behind theirs.
//!   Until then the probe accuses nobody, and a probe whose helpers stay
//!   silent too ends **inconclusive**. So a member that is paused,
//!   overloaded or cut off, and hears nobody, accuses nobody.
//! - **Suspicion and verdicts.** A member whose target missed a probe
//!   suspects it, and sends the accusation to the suspect's `K`
//!   **observers**: the members ranked first for it by a fixed hash, which
//!   probe it out of turn. A suspicion is **confirmed** once `H` members
//!   accused the same incarnation. It turns into a **dead** verdict once a
//!   member has run `F'` rounds, each with a fresh heartbeat from another
//!   member, while it stood, and the fresh heartbeats came from at least
//!   `Q` members (fewer in a small view): `F'` scales with `log10 n` and
//!   falls as confirmations come in. At most one fresh heartbeat counts per
//!   round, so a member that hears many messages decides no sooner than one
//!   that hears few. An unconfirmed suspect is declared dead only after two
//!   probes of the member's own fail as well, which as many others as the
//!   verdict needs witnesses confirm with their nacks. Hearing from the
//!   suspect starts the count again, and the suspect refutes the suspicion
//!   by raising its incarnation; probes sent to a suspect carry the
//!   suspicion, so it hears quickly.
//! - **First members.** The members that were in the view when a suspicion
//!   began, and still are, are its first members. Members that join
//!   meanwhile do not hold the verdict up: it is also due once the progress
//!   is enough for a view of the first members alone, and then one probe of
//!   the member's own decides, or two if the first members did not confirm
//!   the suspicion. Only first members can confirm it, and only their nacks
//!   count for that probe, so a member that is cut off decides nothing with
//!   a newcomer's help. If only this member and the suspect are left of
//!   them, a nack of any member will do.
//! - **Dissemination.** Every change is a rumor that rides, piggybacked, on
//!   pings and acks. Each member sends a rumor at most
//!   `retransmit_mult × ceil(log10(n + 1))` times. Refutations go first,
//!   then other failure news, then the rest, least-sent first within each
//!   class, so the gossip per message stays bounded however large the
//!   cluster, a burst of joins cannot delay a suspicion, and a burst of
//!   failures cannot delay a refutation. A raise of incarnation is a
//!   refutation where the member is held suspected, whatever its metadata
//!   or start; a raise of the same start ([`START_KEY`]) is one where it is
//!   held dead, or a suspicion or death of it was heard within one
//!   suspicion period; it is plain news elsewhere. A stale suspicion or death of the same start
//!   sends the newer record first again, once for each incarnation.
//! - **Repair.** Pings and acks carry a digest of the sender's member set.
//!   A member whose probes keep meeting different digests for
//!   `repair_rounds` rounds exchanges full lists with a peer; this is how a
//!   burst of joins converges. Every `sync_rounds` rounds, each member also
//!   exchanges lists with one random member, which repairs anything gossip
//!   lost.
//! - **Join and leave.** A newcomer joins through *any* member it can reach:
//!   that member adds it, starts the rumor, and sends back its full list. A
//!   member that leaves tells a few members, and the news spreads like any
//!   rumor. A newcomer holds a suspect that its list names in its view, as
//!   all others do, but the suspect may not know it yet: so it decides on
//!   that suspicion only after two probes of its own. It passes on the end
//!   of a member it never knew, so that a burst of joins does not swallow
//!   the news.
//! - **Merge after a partition.** A member keeps each member it declared
//!   dead (or heard declared dead) **lost** for `lost_rounds` rounds of its
//!   own. About `K` members per view, chosen by a fixed hash, try each lost
//!   member once every `rejoin_rounds` rounds, at most one attempt per
//!   round: a ping that carries the dead verdict and the sender's own
//!   record. A lost member that is alive refutes the verdict in its ack and
//!   is back in view; a ping from a member held dead is answered with that
//!   verdict, so it refutes too. An ack that brings its sender back starts
//!   a full-list exchange, which merges the two sides' lists. In a full
//!   list, a dead record about a member held alive at the same or a lower
//!   incarnation is taken as a suspicion by the sender, not as a verdict:
//!   the live member refutes it, while a member that is truly gone is
//!   declared dead as usual. Lost members are tried in the member's own
//!   rounds; no clock decides anything.
//! - **Local health.** A member keeps a score of its own
//!   health, counted in rounds: inconclusive probes and suspicions about
//!   itself raise it, answered probes lower it. Each point makes the member
//!   probe one round less often and wait one round longer for answers, so a
//!   member that is slow itself waits more before it concludes anything.
//!   A member that holds against itself the evidence that the others
//!   need to suspect it is **degraded** ([`Membership::is_degraded`]): one
//!   probe of its own that neither the target nor any helper answered, or,
//!   with nobody but the target to compare with, `alone_misses` direct
//!   probes in a row. It is the one cut off, and knows it before anybody
//!   can declare it dead, since a verdict waits for more. That evidence
//!   does not wait for the health score, as the others' verdict does not:
//!   after a round in which it heard nobody, the member probes at the pace
//!   of a score of 0, and a probe during which nobody was heard asks
//!   helpers and counts as unanswered when it would at a score of 0. A
//!   probe during
//!   which nobody was heard also asks the member heard last, besides the
//!   helpers, so that a member with few live peers among many lost ones
//!   finds one of them.
//! - **Clusters.** A member's metadata can name its node's cluster
//!   ([`CLUSTER_KEY`]). Members probe mostly inside their own cluster and send a
//!   fixed share of probes to other clusters, take helpers from the target's
//!   cluster and from their own, and learn per cluster how many rounds an ack
//!   takes.
//! - **Small groups.** With nobody but the target to compare with (a group
//!   of two), a member falls back to its own rounds: a target that missed
//!   `alone_misses` direct probes in a row is suspected, and a suspicion
//!   counts the member's own rounds as progress.
//! - **Who decides.** In a view of 3 to 7 members, the fresh heartbeats
//!   that a verdict needs come from a majority, this member included; in a
//!   larger one, `Q` members besides this one are enough. So a majority that
//!   is left gives its verdict on all the others, however many are lost at
//!   the same moment. Fewer cannot know whether the others crashed or are
//!   cut off from them, and wait.
//!
//! The state machine is **sans-IO** and reads no clock. The caller drives it
//! with [`Membership::tick`] and [`Membership::receive`], and sends the
//! [`Outgoing`] messages they return over its links. The caller should hand
//! it every message that arrived before the next tick: a member that was
//! paused then hears the answers that waited in its queue before it looks
//! for missing ones. Every random choice is a draw by pedigree
//! ([`noxerve_placement::draw`]): a stream at the pedigree of the member's
//! worker id and incarnation, for one purpose in one round, so it never
//! depends on the order of other choices, and a run is fully determined by
//! its inputs; [`sim`] uses that to test whole clusters in one thread.
//!
//! [`Membership::view`] turns the member list into the
//! [`noxerve_placement::View`] that placement takes as input.
//!
//! The wire format of [`Message`] is provisional; see [`encode`].

#![forbid(unsafe_code)]
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

mod config;
mod exchange;
pub mod list;
pub mod machine;
mod probe;
mod reach;
mod record;
mod rng;
mod rumors;
pub mod sim;
mod verdict;
mod watch;
mod wire;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_placement::draw::{NodeDraws, Purpose};
use noxerve_placement::{Profile, View, WorkerId};

use probe::{Forward, Probe, Ring, Rtt};
use record::{Joining, Lost, Record, Suspicion, member};
use rumors::Rumors;

pub use config::Config;
pub use machine::Input;
pub use rng::Rng;
pub use wire::{
    CLUSTER_KEY, DecodeError, Message, Meta, START_KEY, Status, Update, decode, encode,
};

/// The metadata a worker announces for its node: the cluster of the node
/// profile, under [`CLUSTER_KEY`]. Callers may add keys of their own.
pub fn node_meta(profile: &Profile) -> Meta {
    let mut meta = Meta::new();
    if let Some(cluster) = &profile.cluster {
        meta.insert(CLUSTER_KEY.to_string(), cluster.clone());
    }
    meta
}

/// A message to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// The receiver's peer ID. `None` only for a join request, sent to an
    /// address before the receiver's ID is known.
    pub to: Option<WorkerId>,
    /// The receiver's link address. `None` when answering a worker that is
    /// not in the member list yet: the caller answers over the link the
    /// request came in on.
    pub addr: Option<String>,
    /// The message. [`encode`] turns it into bytes.
    pub message: Message,
}

/// The start of a member's process that a record names, by its
/// [`START_KEY`] metadata: the incarnation of that start. `None` if the
/// record names none, or one that is not a number.
pub type Start = Option<u64>;

/// The start that `meta` names.
pub fn start_of(meta: &Meta) -> Start {
    meta.get(START_KEY)?.parse().ok()
}

/// Something that changed, for the caller to act on.
///
/// An event about a member's liveness names the start of the member's
/// process it is about ([`Start`]), as the record it was taken on names it:
/// a member that restarts runs a new start, and news of the old one, as a
/// death that comes late, is no news of the new one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A member entered the view: it is new, or it came back with a higher
    /// incarnation after being declared dead or gone.
    Joined(WorkerId, Start),
    /// A member is suspected. It stays in the view for now.
    Suspected(WorkerId, Start),
    /// A suspected member refuted the suspicion.
    Recovered(WorkerId, Start),
    /// A member announced a new address or new metadata.
    Updated(WorkerId),
    /// A member was declared dead and left the view.
    Died(WorkerId, Start),
    /// A member left on purpose and left the view.
    Left(WorkerId, Start),
    /// This member was suspected, declared dead or reported gone, and
    /// refuted it with a new incarnation.
    Refuted {
        /// The new incarnation.
        incarnation: u64,
    },
    /// Which members are [out of reach](Membership::is_out_of_reach) may
    /// have changed, with no other event that says so: this member no
    /// longer hears enough others to decide anything, or does again.
    Reach,
}

/// What a call produced: messages to send and events to handle. Two are
/// equal when they send and report the same.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// Messages to send, in order.
    pub messages: Vec<Outgoing>,
    /// Events, in the order they happened.
    pub events: Vec<Event>,
    /// The suspicions the call began, with the incarnation suspected: also
    /// one of a member already suspected at a lower incarnation, which
    /// raises no event. For the simulator's measurements.
    pub(crate) suspicions: Vec<(WorkerId, u64)>,
}

impl PartialEq for Output {
    fn eq(&self, other: &Self) -> bool {
        self.messages == other.messages && self.events == other.events
    }
}

impl Eq for Output {}

/// A read-only look at one known member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member<'a> {
    /// Its peer ID.
    pub id: WorkerId,
    /// Its incarnation number, as last heard.
    pub incarnation: u64,
    /// Its status, as this member believes.
    pub status: Status,
    /// Its link address.
    pub addr: &'a str,
    /// Its metadata.
    pub meta: &'a Meta,
}

/// One worker's membership state machine. See the crate documentation.
#[derive(Clone)]
pub struct Membership {
    config: Config,
    id: WorkerId,
    incarnation: u64,
    addr: String,
    meta: Meta,
    left: bool,
    joined: bool,
    started: bool,
    members: BTreeMap<WorkerId, Record>,
    in_view: usize,
    /// How many members ever entered the view.
    arrivals: u64,
    /// Some suspicions have no first members yet.
    unsettled: bool,
    epoch: u64,
    draws: NodeDraws,
    seq: u64,
    /// The rounds this member has run: its heartbeat.
    round: u64,
    /// Fresh heartbeats observed in all.
    progress: u64,
    /// The round of the latest fresh heartbeat.
    last_fresh: u64,
    /// The members whose fresh heartbeats came in this round and the one
    /// before, with the round of the latest.
    recent: BTreeMap<WorkerId, u64>,
    /// The member that sent the last fresh heartbeat.
    last_heard: Option<WorkerId>,
    /// The members heard last, oldest first, each with the round it was
    /// last heard in: as many as any verdict needs witnesses.
    latest: VecDeque<(u64, WorkerId)>,
    /// The round in which a member last came into the view.
    grown: u64,
    /// What [`Event::Reach`] last told: `None` while this member decides,
    /// and otherwise the members it still hears.
    cut_off: Option<Vec<WorkerId>>,
    /// The round in which this member, degraded, came to hear too few,
    /// while it does.
    cut_at: Option<u64>,
    /// How many of this member's own probes in a row ended without an
    /// answer from anybody: no ack, no nack, and no fresh heartbeat.
    unanswered: u32,
    /// How many of those were direct probes with no helper to ask.
    missed: u32,
    /// Nobody was heard from the ping of a probe to the end of its direct
    /// phase, nor since.
    hears_nobody: bool,
    /// Probes running, by sequence number.
    probes: BTreeMap<u64, Probe>,
    /// Probes that ended after their direct phase, by sequence number: the
    /// target and the round the ping went out. A late direct ack still
    /// measures the rounds an ack takes.
    ended: BTreeMap<u64, (WorkerId, u64)>,
    next_probe: u64,
    /// The round of the latest regular probe.
    probed: u64,
    /// Probe targets in this member's cluster (every member, without cluster
    /// awareness), and in other clusters.
    local: Ring,
    remote: Ring,
    /// Accumulates `cross_cluster_share` per probe; a probe crosses clusters when
    /// it reaches 1.
    cross_credit: f64,
    /// The local health score, from 0 to `awareness_max - 1`.
    health: u32,
    /// Round-trip estimates by cluster, in rounds ("" for members without one).
    rtt: BTreeMap<String, Rtt>,
    suspects: BTreeMap<WorkerId, Suspicion>,
    /// Suspects this member checks itself, before a verdict.
    urgent: VecDeque<WorkerId>,
    /// Suspects this member observes, to probe out of turn.
    confirm: VecDeque<WorkerId>,
    /// Direct probes missed in a row, by target, when no helper exists.
    alone: BTreeMap<WorkerId, u32>,
    /// Once this member left: the members it still has messages for, whose
    /// failures it keeps detecting ([`watch`](Self::watch)).
    watching: BTreeSet<WorkerId>,
    /// The watched member probed last in turn.
    watched_last: Option<WorkerId>,
    forwards: BTreeMap<u64, Forward>,
    rumors: Rumors,
    /// Dead and left members, with the progress when they were buried and
    /// the incarnation and start buried, as one incarnation may come again
    /// in a later start.
    graves: VecDeque<(u64, WorkerId, u64, Start)>,
    /// Members declared dead after they were in the view, to try again.
    lost: BTreeMap<WorkerId, Lost>,
    join: Option<Joining>,
    next_sync: u64,
    next_repair: u64,
    mismatch_since: Option<u64>,
    /// Members this member heard suspected or declared dead, and the last
    /// round of one suspicion period since it last did, taken when it did:
    /// until then, a raise of theirs is passed on as a refutation.
    accused: BTreeMap<WorkerId, u64>,
    /// Members whose alive record this member sent ahead of failure news
    /// again on a stale accusation, and at which incarnation.
    renewed: BTreeMap<WorkerId, u64>,
    quiet: bool,
    digest: u64,
    out: Output,
}

impl Membership {
    /// Creates the state machine of worker `id`, reachable at `addr`.
    ///
    /// Every random choice is a draw of `draws`, the draws of this worker's
    /// own loop ([`NodeDraws`]): a stream per purpose and round, so no
    /// choice depends on the order of others. The member starts alone, with
    /// incarnation 0: call [`join`](Self::join) next.
    ///
    /// # Panics
    ///
    /// If `config.controls` is 0 or above `config.indirect_checks`, if
    /// `config.probe_rounds` is 0 or above `config.max_probe_rounds`, or if
    /// `config.observers` or `config.confirmations` is 0.
    pub fn new(
        id: WorkerId,
        addr: impl Into<String>,
        meta: Meta,
        config: Config,
        draws: NodeDraws,
    ) -> Self {
        assert!(
            config.controls >= 1 && config.controls <= config.indirect_checks,
            "controls must be from 1 to indirect_checks"
        );
        assert!(
            config.probe_rounds >= 1 && config.probe_rounds <= config.max_probe_rounds,
            "probe_rounds must be from 1 to max_probe_rounds"
        );
        assert!(
            config.observers >= 1 && config.confirmations >= 1,
            "observers and confirmations must be positive"
        );
        Self {
            config,
            id,
            incarnation: 0,
            addr: addr.into(),
            meta,
            left: false,
            joined: false,
            started: false,
            members: BTreeMap::new(),
            in_view: 0,
            arrivals: 0,
            unsettled: false,
            epoch: 0,
            draws,
            seq: 0,
            round: 0,
            progress: 0,
            last_fresh: 0,
            recent: BTreeMap::new(),
            last_heard: None,
            latest: VecDeque::new(),
            grown: 0,
            cut_off: None,
            cut_at: None,
            unanswered: 0,
            missed: 0,
            hears_nobody: false,
            probes: BTreeMap::new(),
            ended: BTreeMap::new(),
            next_probe: 0,
            probed: 0,
            local: Ring::default(),
            remote: Ring::default(),
            cross_credit: 0.0,
            health: 0,
            rtt: BTreeMap::new(),
            suspects: BTreeMap::new(),
            urgent: VecDeque::new(),
            confirm: VecDeque::new(),
            alone: BTreeMap::new(),
            watching: BTreeSet::new(),
            watched_last: None,
            forwards: BTreeMap::new(),
            rumors: Rumors::default(),
            graves: VecDeque::new(),
            lost: BTreeMap::new(),
            join: None,
            next_sync: 0,
            next_repair: 0,
            mismatch_since: None,
            accused: BTreeMap::new(),
            renewed: BTreeMap::new(),
            quiet: false,
            digest: mix(id),
            out: Output::default(),
        }
    }

    /// This member's peer ID.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// The next stream of `purpose` in this member's current round.
    fn stream(&mut self, purpose: Purpose) -> Rng {
        self.draws.set_round(self.round);
        Rng::new(self.draws.seed(purpose))
    }

    /// This member's link address.
    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// This member's current incarnation number.
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }

    /// The configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The rounds this member has run, which is also its heartbeat.
    pub fn round(&self) -> u64 {
        self.round
    }

    /// The fresh heartbeats this member has observed in all: the progress
    /// of the others, as it saw it.
    pub fn progress(&self) -> u64 {
        self.progress
    }

    /// The largest heartbeat this member heard from member `id` in its
    /// current incarnation, if any. It grows while `id` makes progress, so
    /// a caller can wait for evidence of life by watching it.
    pub fn heartbeat_of(&self, id: WorkerId) -> Option<u64> {
        let r = self.members.get(&id)?;
        (r.beat_at == r.incarnation && r.beat > 0).then_some(r.beat)
    }

    /// The local view epoch. It increases by one on every change to the
    /// view's member set.
    ///
    /// The epoch is local: two members with the same member list may have
    /// different epochs, so epochs order the views of one member, not the
    /// views of different members.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// A digest of the view's member set: the XOR of a fixed hash of each
    /// member's ID. Unlike the epoch it is the same on every worker with
    /// the same member set, so two workers can compare views with it.
    /// Probes carry it, to detect lists that gossip has not reconciled.
    pub fn digest(&self) -> u64 {
        self.digest
    }

    /// This member's cluster, from its metadata ([`CLUSTER_KEY`]).
    pub fn cluster(&self) -> Option<&str> {
        self.meta.get(CLUSTER_KEY).map(String::as_str)
    }

    /// The local health score, from 0 (healthy) to
    /// `config.awareness_max - 1`. Each point makes this member probe one
    /// round less often and wait one more round for answers.
    pub fn local_health(&self) -> u32 {
        self.health
    }

    /// Whether this member is degraded: others are in its view, but it
    /// holds against itself the evidence that the others need to suspect
    /// it, with no fresh heartbeat from anybody since. That is one probe of
    /// its own that neither the target nor any helper answered, or, with
    /// no helper to ask (a group of two, or all others suspected),
    /// `config.alone_misses` direct probes in a row. A verdict of the others
    /// on this member waits for at least `suspicion_rounds` rounds more, so
    /// a member cut off knows it first. A degraded member is the one cut
    /// off, or the only one left running; it accuses nobody, since its
    /// probes stay inconclusive.
    pub fn is_degraded(&self) -> bool {
        // A probe that asked helpers is the evidence by itself; direct
        // probes alone are once there are `alone_misses` of them.
        let helped = self.unanswered > self.missed;
        !self.left && self.in_view > 0 && (helped || self.missed >= self.config.alone_misses)
    }

    /// Whether this member hears nobody just now: others are in its view,
    /// and no fresh heartbeat came from any of them since it sent a probe
    /// whose direct phase is over. One fresh heartbeat undoes it. It comes
    /// long before [`is_degraded`](Self::is_degraded) and accuses nobody:
    /// it only says that no answer of another member arrives here now, be
    /// it their fault or this member's.
    pub fn hears_nobody(&self) -> bool {
        !self.left && self.in_view > 0 && self.hears_nobody
    }

    /// How many rounds a direct probe of a member of `cluster` (`None`: a
    /// member without one) waits for its ack before it asks helpers, with
    /// the local health score added.
    pub fn probe_rounds_for(&self, cluster: Option<&str>) -> u32 {
        self.base_rounds(cluster.unwrap_or("")) + self.health
    }

    /// How many rumors wait to be piggybacked. For diagnostics.
    pub fn pending_rumors(&self) -> usize {
        self.rumors.len()
    }

    /// The lost members: those this member held in its view and then saw
    /// declared dead, and that it still tries now and then (see
    /// `Config::rejoin_rounds`), ordered by ID.
    pub fn lost(&self) -> impl Iterator<Item = WorkerId> + '_ {
        self.lost.keys().copied()
    }

    /// Whether a join completed (a member list arrived), or this member
    /// started a new cluster by joining with no addresses.
    pub fn is_joined(&self) -> bool {
        self.joined
    }

    /// Whether [`leave`](Self::leave) was called.
    pub fn has_left(&self) -> bool {
        self.left
    }

    /// The number of members in the view, this one included unless it left.
    pub fn len(&self) -> usize {
        self.in_view + usize::from(!self.left)
    }

    /// Whether the view is empty, which happens only after leaving alone.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The current view: every member that is alive or suspected, this one
    /// included unless it left, at the local epoch.
    pub fn view(&self) -> View {
        let others = self
            .members
            .iter()
            .filter(|(_, r)| r.status.in_view())
            .map(|(&id, _)| id);
        let me = (!self.left).then_some(self.id);
        View::new(self.epoch, others.chain(me))
    }

    /// What this member believes about `id`, itself included.
    pub fn status(&self, id: WorkerId) -> Option<Status> {
        if id == self.id {
            return Some(if self.left {
                Status::Left
            } else {
                Status::Alive
            });
        }
        self.members.get(&id).map(|r| r.status)
    }

    /// Another member's record, if known.
    pub fn member(&self, id: WorkerId) -> Option<Member<'_>> {
        self.members.get(&id).map(|r| member(id, r))
    }

    /// Every other known member, including recently dead and left ones,
    /// ordered by ID.
    pub fn members(&self) -> impl Iterator<Item = Member<'_>> {
        self.members.iter().map(|(&id, r)| member(id, r))
    }

    /// The members that surely lived a moment ago, each with the round its
    /// last fresh heartbeat came in: this round or the one before, and it
    /// is in the view and not suspected. They are few, however large the
    /// view is.
    pub fn heard_lately(&self) -> impl Iterator<Item = (WorkerId, u64)> {
        let well =
            |id: &WorkerId| (self.members.get(id)).is_some_and(|r| r.status == Status::Alive);
        (self.recent.iter())
            .filter(move |(id, _)| well(id))
            .map(|(&id, &round)| (id, round))
    }

    /// The members of the view that are suspected now, ordered by ID.
    pub fn suspects(&self) -> impl Iterator<Item = WorkerId> {
        self.suspects.keys().copied()
    }

    /// The observers of member `id` in this member's view: the up to
    /// `config.observers` members, this one included, that a fixed hash of
    /// both ids ranks first, the suspect itself and suspected members
    /// left out. Every member with the same view computes the same list.
    pub fn observers_of(&self, id: WorkerId) -> Vec<WorkerId> {
        let k = self.config.observers;
        let key = mix(id);
        let me = (!self.left).then_some(self.id);
        let candidates = self
            .members
            .iter()
            .filter(|(_, r)| r.status == Status::Alive)
            .map(|(&m, _)| m)
            .chain(me)
            .filter(|&m| m != id);
        // The k largest scores, ties broken by id.
        let mut top: Vec<(u64, WorkerId)> = Vec::with_capacity(k + 1);
        for m in candidates {
            let score = (mix(key ^ m), m);
            if top.len() == k && score <= top[k - 1] {
                continue;
            }
            let at = top.partition_point(|s| *s > score);
            top.insert(at, score);
            top.truncate(k);
        }
        top.into_iter().map(|(_, m)| m).collect()
    }

    /// `id` entered or left the view.
    fn view_changed(&mut self, id: WorkerId) {
        self.epoch += 1;
        self.digest ^= mix(id);
    }

    /// Compares a peer's view digest with this member's. When every probe
    /// exchange for `repair_rounds` rounds showed a different member list,
    /// gossip is not catching up (typically after many workers joined at
    /// once): exchange full lists with the peer.
    fn compare_digest(&mut self, from: WorkerId, digest: u64) {
        if self.left || !self.joined || digest == self.digest {
            self.mismatch_since = None;
            return;
        }
        let round = self.round;
        let repair = u64::from(self.config.repair_rounds.max(1));
        let since = *self.mismatch_since.get_or_insert(round);
        if round >= since + repair && round >= self.next_repair {
            self.mismatch_since = None;
            self.next_repair = round + repair;
            let members = self.full_state();
            self.send(
                from,
                Message::Sync {
                    heartbeat: 0,
                    members,
                    reply: true,
                },
            );
        }
    }
}

/// A fixed 64-bit mix of a member ID (one step of SplitMix64). View
/// digests are the XOR of it over the members, so every worker computes the
/// same digest for the same member set, in any order; observers are ranked
/// by it too.
fn mix(id: WorkerId) -> u64 {
    Rng::new(id).next_u64()
}

/// Up to `count` distinct random members that pass `keep`, by reservoir
/// sampling: one pass, uniform choice.
fn sample(
    members: &BTreeMap<WorkerId, Record>,
    rng: &mut Rng,
    count: usize,
    keep: impl Fn(WorkerId, &Record) -> bool,
) -> Vec<WorkerId> {
    let mut picked = Vec::with_capacity(count);
    if count == 0 {
        return picked;
    }
    let mut seen = 0u64;
    for (&id, r) in members {
        if !keep(id, r) {
            continue;
        }
        seen += 1;
        if picked.len() < count {
            picked.push(id);
        } else {
            let j = rng.below(seen) as usize;
            if j < count {
                picked[j] = id;
            }
        }
    }
    picked
}

#[cfg(test)]
mod tests;
