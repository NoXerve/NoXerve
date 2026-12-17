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
//!   `Q` members: `F'` scales with `log10 n` and falls as confirmations
//!   come in. At most one fresh heartbeat counts per round, so a member
//!   that hears many messages decides no sooner than one that hears few.
//!   An unconfirmed suspect is declared dead only after two probes of the
//!   member's own fail as well. Hearing from the suspect starts the count
//!   again, and the suspect refutes the suspicion by raising its
//!   incarnation; probes sent to a suspect carry the suspicion, so it hears
//!   quickly.
//! - **Dissemination.** Every change is a rumor that rides, piggybacked, on
//!   pings and acks. Each member sends a rumor at most
//!   `retransmit_mult × ceil(log10(n + 1))` times. Refutations go first,
//!   then other failure news, then the rest, least-sent first within each
//!   class, so the gossip per message stays bounded however large the
//!   cluster, a burst of joins cannot delay a suspicion, and a burst of
//!   failures cannot delay a refutation.
//! - **Repair.** Pings and acks carry a digest of the sender's member set.
//!   A member whose probes keep meeting different digests for
//!   `repair_rounds` rounds exchanges full lists with a peer; this is how a
//!   burst of joins converges. Every `sync_rounds` rounds, each member also
//!   exchanges lists with one random member, which repairs anything gossip
//!   lost.
//! - **Join and leave.** A newcomer joins through *any* member it can reach:
//!   that member adds it, starts the rumor, and sends back its full list. A
//!   member that leaves tells a few members, and the news spreads like any
//!   rumor.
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
//!   A member that hears no fresh heartbeat at all for `degraded_rounds`
//!   rounds is **degraded** ([`Membership::is_degraded`]): it is the one
//!   cut off.
//! - **Clusters.** A member's metadata can name its node's cluster
//!   ([`CLUSTER_KEY`]). Members probe mostly inside their own cluster and send a
//!   fixed share of probes to other clusters, take helpers from the target's
//!   cluster and from their own, and learn per cluster how many rounds an ack
//!   takes.
//! - **Small groups.** With nobody but the target to compare with (a group
//!   of two), a member falls back to its own rounds: a target that missed
//!   `alone_misses` direct probes in a row is suspected, and a suspicion
//!   counts the member's own rounds as progress.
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

pub mod machine;
mod rng;
pub mod sim;
mod wire;

pub use machine::Input;
pub use rng::Rng;

use noxerve_placement::draw::{NodeDraws, Purpose};
pub use wire::{CLUSTER_KEY, DecodeError, Message, Meta, Status, Update, decode, encode};

use noxerve_placement::{Profile, View, WorkerId};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Tuning, in rounds of the member's own loop and in counts of messages.
/// The defaults suit a local network or a data centre at one round per
/// second; local health awareness and cluster awareness make them hold on
/// slow members and between distant clusters too.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// How many members are asked to probe indirectly (`k`): the
    /// helpers of a rank probe. Also the number of members a leaving
    /// member tells directly. Default 3.
    pub indirect_checks: usize,
    /// How many helpers must answer with a nack, while the target does not
    /// answer, for the target to miss the probe: the controls of a rank
    /// probe. At most `indirect_checks`; fewer are needed when fewer
    /// helpers exist. Default 2.
    pub controls: usize,
    /// How many rounds a direct ack may take before the probe asks
    /// helpers, for a cluster with no learned round trips (or with
    /// `learn_rounds` off). 1: the ack is due before the prober's next
    /// round. Default 1.
    pub probe_rounds: u32,
    /// Learn per cluster how many rounds an ack takes, from the answered
    /// direct probes: a smoothed count and its mean deviation, as TCP
    /// estimates round trips, giving `ceil(srtt + 4 × rttvar)`
    /// rounds, between `probe_rounds` and `max_probe_rounds`. Members
    /// without a cluster share one estimate. Default on.
    pub learn_rounds: bool,
    /// The most rounds a learned direct phase lasts. Default 4.
    pub max_probe_rounds: u32,
    /// Fixed direct phases for some clusters, in rounds, used instead of
    /// learned ones. Default none.
    pub cluster_rounds: BTreeMap<String, u32>,
    /// The observers of a member (`K`): the members ranked first for it by
    /// a fixed hash of both ids. When it is suspected, its observers probe
    /// it out of turn, and every accuser sends its accusation to them.
    /// Default 5.
    pub observers: usize,
    /// How many members must accuse the same incarnation for a suspicion to
    /// be confirmed (`H`), the first accuser included. Fewer are needed in
    /// views too small to produce them. Default 3.
    pub confirmations: usize,
    /// The progress a confirmed suspicion waits for before its verdict, in
    /// rounds of this member with a fresh heartbeat from another member,
    /// is `suspicion_mult × max(1, log10 n)`. Default 4: 8 rounds with 100
    /// members, 12 with 1000.
    pub suspicion_mult: u32,
    /// A suspicion nobody confirms waits `suspicion_max_mult` times as long.
    /// In between, the wait falls logarithmically with the confirmations.
    /// Default 6.
    pub suspicion_max_mult: u32,
    /// The fresh heartbeats counted toward a verdict must come from at least
    /// this many distinct members other than the suspect (`Q`). Fewer are
    /// needed in views too small to provide them. Default 3.
    pub witnesses: usize,
    /// Each member sends a rumor at most
    /// `retransmit_mult × ceil(log10(n + 1))` times.
    /// Default 4: 12 times with 100 members, 16 with 1000.
    pub retransmit_mult: u32,
    /// The most updates piggybacked on one message. Default 16.
    pub max_piggyback: usize,
    /// Rounds between two full-list exchanges with a random member. Above
    /// 32 members it is multiplied by `ceil(log2(n / 32))`, so the cost per
    /// member stays modest as lists grow. Default 30.
    pub sync_rounds: u32,
    /// When every probe exchange for this many rounds showed a peer with a
    /// different member list (by digest), exchange full lists with that
    /// peer. A single change spreads by gossip well within it; a burst of
    /// joins does not. At most one such exchange per member per
    /// `repair_rounds`. Default 5.
    pub repair_rounds: u32,
    /// How many rounds a newcomer waits for an answer before it tries the
    /// next address. Default 1.
    pub join_rounds: u32,
    /// Records of dead and left members are kept until this member has
    /// observed this many fresh heartbeats since, so that stale gossip
    /// cannot bring them back. Default 240.
    pub tombstone_heartbeats: u64,
    /// A worker that this member held in its view and then saw declared
    /// dead is **lost**: about `observers` of the workers in each view
    /// try it again once every `rejoin_rounds` of their own rounds, so
    /// that two sides of a partition that declared each other dead find
    /// each other once it heals. Each member makes at most one such
    /// attempt per round. Default 10.
    pub rejoin_rounds: u32,
    /// How many of its own rounds a member remembers a lost worker, if it
    /// does not come back. A partition that lasts longer heals only
    /// through the workers that remember the other side longer, or a
    /// restart. Default 3600.
    pub lost_rounds: u64,
    /// Local health awareness: one more than the highest
    /// local health score. Each point of the score makes the member probe
    /// one round less often and wait one more round for direct acks and
    /// for nacks. An inconclusive probe raises the score by the number of
    /// helpers in this member's own cluster that did not answer (at least 1),
    /// a refuted suspicion about this member raises it by 1, and every
    /// answered probe lowers it by 1. 1 turns local health awareness off.
    /// Default 8.
    pub awareness_max: u32,
    /// A member that heard no fresh heartbeat for this many rounds, while
    /// others are in its view, is degraded. Default 5.
    pub degraded_rounds: u32,
    /// With nobody but the target to compare with, a target that missed
    /// this many direct probes in a row is suspected. Default 3.
    pub alone_misses: u32,
    /// Cluster-aware probing, for members whose metadata names a cluster
    /// ([`CLUSTER_KEY`]): most probes go to members of the same cluster, a share
    /// `cross_cluster_share` to members of other clusters, and an indirect probe
    /// of a member in another cluster asks helpers from that cluster and, as
    /// controls, from this member's own. Default on.
    pub cluster_aware: bool,
    /// The share of probes sent to members of other clusters, from 0 to 1.
    /// Probes alternate deterministically, so with 0.25 every fourth probe
    /// crosses clusters. Each member is still probed about once per round on
    /// average; a member whose whole cluster fails is probed from outside
    /// about `cross_cluster_share` times per round. 0 means clusters never probe
    /// each other, which leaves failures of a whole cluster undetected.
    /// Default 0.25.
    pub cross_cluster_share: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            indirect_checks: 3,
            controls: 2,
            probe_rounds: 1,
            learn_rounds: true,
            max_probe_rounds: 4,
            cluster_rounds: BTreeMap::new(),
            observers: 5,
            confirmations: 3,
            suspicion_mult: 4,
            suspicion_max_mult: 6,
            witnesses: 3,
            retransmit_mult: 4,
            max_piggyback: 16,
            sync_rounds: 30,
            repair_rounds: 5,
            join_rounds: 1,
            tombstone_heartbeats: 240,
            rejoin_rounds: 10,
            lost_rounds: 3600,
            awareness_max: 8,
            degraded_rounds: 5,
            alone_misses: 3,
            cluster_aware: true,
            cross_cluster_share: 0.25,
        }
    }
}

impl Config {
    /// The defaults with local health awareness, cluster awareness and learned
    /// rounds all off. For comparisons.
    pub fn uniform() -> Self {
        Self {
            awareness_max: 1,
            cluster_aware: false,
            learn_rounds: false,
            ..Self::default()
        }
    }

    /// The rounds with others' progress a fully confirmed suspicion waits
    /// for, in a view of `n` members.
    pub fn suspicion_rounds(&self, n: usize) -> u64 {
        let units = self.suspicion_mult as f64 * (n.max(1) as f64).log10().max(1.0);
        (units.ceil() as u64).max(1)
    }

    /// The rounds with others' progress a suspicion waits for after
    /// `confirmations` accusers besides the first, in a view of `n`
    /// members.
    pub fn suspicion_rounds_after(&self, n: usize, confirmations: usize) -> u64 {
        let min = self.suspicion_rounds(n);
        let max = min * u64::from(self.suspicion_max_mult.max(1));
        let k = self.confirmations_in(n).saturating_sub(1);
        if k == 0 || confirmations >= k {
            return min;
        }
        let fraction = ((confirmations + 1) as f64).ln() / ((k + 1) as f64).ln();
        let wait = max as f64 - (max - min) as f64 * fraction;
        (wait.ceil() as u64).clamp(min, max)
    }

    /// The accusers that confirm a suspicion in a view of `n` members:
    /// `confirmations`, or everyone but the suspect in a smaller view.
    pub fn confirmations_in(&self, n: usize) -> usize {
        self.confirmations.min(n.saturating_sub(1)).max(1)
    }

    /// The distinct members whose fresh heartbeats a verdict needs, in a
    /// view of `n` members: `witnesses`, or everyone but this member and
    /// the suspect in a smaller view. 0 means that this member's own
    /// rounds count instead.
    pub fn witnesses_in(&self, n: usize) -> usize {
        self.witnesses.min(n.saturating_sub(2))
    }

    /// How often each member sends one rumor, in a view of `n` members.
    pub fn retransmit_limit(&self, n: usize) -> u32 {
        let log = ((n + 1) as f64).log10().ceil() as u32;
        (self.retransmit_mult * log).max(1)
    }

    /// The rounds between full-list exchanges in a view of `n` members.
    pub fn sync_rounds_for(&self, n: usize) -> u32 {
        let scale = if n <= 32 {
            1
        } else {
            ((n as f64 / 32.0).log2().ceil() as u32).max(1)
        };
        self.sync_rounds.max(1) * scale
    }

    /// Whether local health awareness is on.
    fn awareness(&self) -> bool {
        self.awareness_max > 1
    }
}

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

/// Something that changed, for the caller to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A member entered the view: it is new, or it came back with a higher
    /// incarnation after being declared dead or gone.
    Joined(WorkerId),
    /// A member is suspected. It stays in the view for now.
    Suspected(WorkerId),
    /// A suspected member refuted the suspicion.
    Recovered(WorkerId),
    /// A member announced a new address or new metadata.
    Updated(WorkerId),
    /// A member was declared dead and left the view.
    Died(WorkerId),
    /// A member left on purpose and left the view.
    Left(WorkerId),
    /// This member was suspected, declared dead or reported gone, and
    /// refuted it with a new incarnation.
    Refuted {
        /// The new incarnation.
        incarnation: u64,
    },
}

/// What a call produced: messages to send and events to handle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Messages to send, in order.
    pub messages: Vec<Outgoing>,
    /// Events, in the order they happened.
    pub events: Vec<Event>,
}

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

#[derive(Clone, Debug)]
struct Record {
    incarnation: u64,
    status: Status,
    addr: String,
    meta: Meta,
    /// The largest heartbeat heard from it, at incarnation `beat_at`.
    beat: u64,
    beat_at: u64,
}

impl Record {
    fn new(u: &Update) -> Self {
        Self {
            incarnation: u.incarnation,
            status: u.status,
            addr: u.addr.clone(),
            meta: u.meta.clone(),
            beat: 0,
            beat_at: u.incarnation,
        }
    }
}

/// A running suspicion: who accused, and the progress of the others while
/// it stood.
#[derive(Clone, Debug, Default)]
struct Suspicion {
    accusers: BTreeSet<WorkerId>,
    /// The rounds of this member in which a fresh heartbeat came from a
    /// member other than the suspect (or all its rounds, in a view too
    /// small for witnesses), since the suspicion started or since the
    /// suspect was last heard.
    progress: u64,
    /// A fresh heartbeat from another member already counted in this
    /// round.
    counted: bool,
    /// Distinct members those heartbeats came from, up to `witnesses`.
    witnesses: BTreeSet<WorkerId>,
    /// The progress is enough but the suspicion is unconfirmed: this
    /// member is probing the suspect itself before it gives a verdict.
    checking: bool,
    /// How many of those probes the suspect missed.
    failed_checks: u32,
}

impl Suspicion {
    /// The suspect was heard from: the count starts again.
    fn restart(&mut self) {
        self.progress = 0;
        self.counted = false;
        self.witnesses.clear();
        self.checking = false;
        self.failed_checks = 0;
    }
}

/// How many of its own probes in a row an unconfirmed suspect must miss
/// before a member declares it dead. One lost-message streak is not enough.
const CHECKS: u32 = 2;

/// A helper nacks once this many of its own ticks have passed since the
/// `PingReq` arrived: one full round, at least.
const NACK_ROUNDS: u64 = 2;

/// A helper relays a late ack for this many rounds after its nack.
const RELAY_ROUNDS: u64 = 2;

#[derive(Clone, Debug)]
struct Probe {
    target: WorkerId,
    /// The round the ping went out.
    sent: u64,
    /// The round at which the direct phase ends.
    due: u64,
    indirect: Option<Indirect>,
}

/// The indirect part of a probe: the helpers asked, and their nacks.
#[derive(Clone, Debug)]
struct Indirect {
    helpers: BTreeSet<WorkerId>,
    nacks: BTreeSet<WorkerId>,
    /// Nacks that make the target miss the probe.
    need: usize,
    /// Helpers whose missing nack counts against this member's health.
    vouching: BTreeSet<WorkerId>,
    /// The round after which the probe ends inconclusive.
    give_up: u64,
}

#[derive(Clone, Copy, Debug)]
struct Forward {
    requester: WorkerId,
    seq: u64,
    target: WorkerId,
    /// The round the `PingReq` arrived.
    received: u64,
    nacked: bool,
}

/// A shuffled round-robin list of probe targets: each member in it is
/// probed once per pass.
#[derive(Clone, Default)]
struct Ring {
    order: Vec<WorkerId>,
    pos: usize,
}

/// A smoothed count of rounds an ack takes, and its mean deviation (RFC
/// 6298 over round counts).
#[derive(Clone, Copy, Debug)]
struct Rtt {
    srtt: f64,
    rttvar: f64,
}

impl Rtt {
    fn new(sample: f64) -> Self {
        Self {
            srtt: sample,
            rttvar: sample / 2.0,
        }
    }

    fn add(&mut self, sample: f64) {
        self.rttvar += ((self.srtt - sample).abs() - self.rttvar) / 4.0;
        self.srtt += (sample - self.srtt) / 8.0;
    }

    fn rounds(&self) -> u32 {
        (self.srtt + 4.0 * self.rttvar).ceil() as u32
    }
}

/// A member this member held in its view and then saw declared dead:
/// where to try it again, in case it is alive on the other side of a
/// partition.
#[derive(Clone, Debug)]
struct Lost {
    addr: String,
    meta: Meta,
    /// The incarnation it was declared dead at.
    incarnation: u64,
    /// The round it was lost.
    since: u64,
    /// The round of the next attempt, or of the next look at whether this
    /// member is one of those that try it.
    next: u64,
}

#[derive(Clone, Debug)]
struct Joining {
    seeds: Vec<String>,
    next: usize,
    /// The address tried last.
    last: Option<String>,
    retry_at: u64,
}

/// Rumors waiting to be piggybacked: one per member. Refutations go first,
/// then failure news (suspicions, deaths, departures), then join and
/// metadata news. Verdicts race against failure news, and a refutation is
/// the only news that stops a false death: when many members fail at once,
/// fresh suspicions and confirmations keep coming, and must not crowd it
/// out. Within each class, least-sent rumors go first, and the newest
/// among equals.
#[derive(Clone, Default)]
struct Rumors {
    by_id: BTreeMap<WorkerId, Rumor>,
    queue: BTreeSet<RumorKey>,
    next: u64,
}

#[derive(Clone)]
struct Rumor {
    update: Update,
    key: RumorKey,
}

/// (class; times sent; newest first; member).
type RumorKey = (Class, u32, Reverse<u64>, WorkerId);

/// The priority class of a rumor, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Refutation,
    Failure,
    News,
}

impl Rumors {
    fn push(&mut self, update: Update, class: Class) {
        self.remove(update.id);
        let key = (class, 0, Reverse(self.next), update.id);
        self.next += 1;
        self.queue.insert(key);
        self.by_id.insert(update.id, Rumor { update, key });
    }

    fn remove(&mut self, id: WorkerId) {
        if let Some(r) = self.by_id.remove(&id) {
            self.queue.remove(&r.key);
        }
    }

    fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Takes up to `max` rumors, `first`'s before all others if there is
    /// one, and counts the transmission.
    fn take(&mut self, max: usize, limit: u32, first: WorkerId, out: &mut Vec<Update>) {
        let mut picked = Vec::with_capacity(max);
        if max > 0
            && let Some(r) = self.by_id.get(&first)
        {
            picked.push(r.key);
        }
        picked.extend(
            self.queue
                .iter()
                .filter(|k| k.3 != first)
                .take(max - picked.len())
                .copied(),
        );
        for key in picked {
            self.queue.remove(&key);
            let (class, sent, order, id) = key;
            let r = self
                .by_id
                .get_mut(&id)
                .expect("every queued rumor has an entry");
            out.push(r.update.clone());
            if sent + 1 >= limit {
                self.by_id.remove(&id);
            } else {
                r.key = (class, sent + 1, order, id);
                self.queue.insert(r.key);
            }
        }
    }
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
    epoch: u64,
    draws: NodeDraws,
    seq: u64,
    /// The rounds this member has run: its heartbeat.
    round: u64,
    /// Fresh heartbeats observed in all.
    progress: u64,
    /// The round of the latest fresh heartbeat.
    last_fresh: u64,
    /// Probes running, by sequence number.
    probes: BTreeMap<u64, Probe>,
    /// Probes that ended after their direct phase, by sequence number: the
    /// target and the round the ping went out. A late direct ack still
    /// measures the rounds an ack takes.
    ended: BTreeMap<u64, (WorkerId, u64)>,
    next_probe: u64,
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
    forwards: BTreeMap<u64, Forward>,
    rumors: Rumors,
    /// Dead and left members: the progress when they were buried.
    graves: VecDeque<(u64, WorkerId, u64)>,
    /// Members declared dead after they were in the view, to try again.
    lost: BTreeMap<WorkerId, Lost>,
    join: Option<Joining>,
    next_sync: u64,
    next_repair: u64,
    mismatch_since: Option<u64>,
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
            epoch: 0,
            draws,
            seq: 0,
            round: 0,
            progress: 0,
            last_fresh: 0,
            probes: BTreeMap::new(),
            ended: BTreeMap::new(),
            next_probe: 0,
            local: Ring::default(),
            remote: Ring::default(),
            cross_credit: 0.0,
            health: 0,
            rtt: BTreeMap::new(),
            suspects: BTreeMap::new(),
            urgent: VecDeque::new(),
            confirm: VecDeque::new(),
            alone: BTreeMap::new(),
            forwards: BTreeMap::new(),
            rumors: Rumors::default(),
            graves: VecDeque::new(),
            lost: BTreeMap::new(),
            join: None,
            next_sync: 0,
            next_repair: 0,
            mismatch_since: None,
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
    /// heard no fresh heartbeat from any of them for `degraded_rounds`
    /// rounds. A degraded member is the one cut off, or the only one left
    /// running; it accuses nobody, since its probes stay inconclusive.
    pub fn is_degraded(&self) -> bool {
        !self.left
            && self.in_view > 0
            && self.round.saturating_sub(self.last_fresh) >= u64::from(self.config.degraded_rounds)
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

    /// Joins a cluster through any of `seeds`, the link addresses of members
    /// (any members: none has a special role). They are tried one at a time,
    /// starting with a random one, a new one every `join_rounds` rounds or
    /// as soon as the caller reports the current one
    /// [`unreachable`](Self::unreachable), until one answers. With no
    /// seeds, this member starts a new cluster on its own.
    pub fn join(&mut self, seeds: impl IntoIterator<Item = String>) -> Output {
        self.init();
        let seeds: Vec<String> = seeds.into_iter().filter(|s| *s != self.addr).collect();
        // Announce this member through its own gossip too, not only through
        // the member that lets it in.
        self.rumors.push(self.self_update(), Class::News);
        if seeds.is_empty() {
            self.joined = true;
            self.join = None;
        } else {
            let next = self.stream(Purpose::JoinOrder).index(seeds.len());
            self.join = Some(Joining {
                seeds,
                next,
                last: None,
                retry_at: self.round,
            });
            self.retry_join();
        }
        self.take_output()
    }

    /// The caller could not reach `addr`: its link driver failed to open a
    /// link there. A join waiting on that address tries the next one at
    /// once. Nothing else depends on it: probes find out by themselves.
    pub fn unreachable(&mut self, addr: &str) -> Output {
        self.init();
        if self
            .join
            .as_ref()
            .is_some_and(|j| j.last.as_deref() == Some(addr) && j.seeds.len() > 1)
        {
            self.retry_join();
        }
        self.take_output()
    }

    /// Leaves the cluster: tells `indirect_checks` members directly and
    /// lets the announcement spread with gossip. The member stops probing,
    /// but keeps answering probes (which carry the announcement) until the
    /// caller stops driving it.
    pub fn leave(&mut self) -> Output {
        self.init();
        if self.left {
            return self.take_output();
        }
        self.left = true;
        self.incarnation += 1;
        self.view_changed(self.id);
        self.probes.clear();
        self.ended.clear();
        self.join = None;
        self.suspects.clear();
        self.urgent.clear();
        self.confirm.clear();
        self.lost.clear();
        let me = self.self_update();
        self.rumors.push(me.clone(), Class::Failure);
        for helper in self.pick_alive(self.config.indirect_checks.max(1), None) {
            self.send(
                helper,
                Message::Gossip {
                    heartbeat: 0,
                    gossip: vec![me.clone()],
                },
            );
        }
        self.take_output()
    }

    /// Announces new metadata, with a new incarnation.
    pub fn set_meta(&mut self, meta: Meta) -> Output {
        self.init();
        if !self.left && meta != self.meta {
            self.meta = meta;
            self.incarnation += 1;
            self.rumors.push(self.self_update(), Class::News);
        }
        self.take_output()
    }

    /// Runs one round: raises the heartbeat, moves running probes on
    /// (unanswered direct probes ask helpers, helpers that waited a full
    /// round nack, probes that got no controls end inconclusive), starts
    /// the round's probe, retries a join and starts the periodic full-list
    /// exchange. Call it once per round of the caller's loop, after
    /// handing over every message that arrived before it.
    pub fn tick(&mut self) -> Output {
        self.init();
        self.round += 1;
        if self.join.as_ref().is_some_and(|j| self.round >= j.retry_at) {
            self.retry_join();
        }
        self.send_nacks();
        if !self.left {
            self.own_progress();
            let suspects: Vec<WorkerId> = self.suspects.keys().copied().collect();
            for id in suspects {
                self.verdict(id);
            }
            for s in self.suspects.values_mut() {
                s.counted = false;
            }
            self.run_probes();
            self.start_probes();
            self.rejoin();
            if self.round >= self.next_sync {
                self.next_sync = self.round + u64::from(self.config.sync_rounds_for(self.len()));
                if let Some(peer) = self.pick_alive(1, None).pop() {
                    let members = self.full_state();
                    self.send(
                        peer,
                        Message::Sync {
                            heartbeat: 0,
                            members,
                            reply: true,
                        },
                    );
                }
            }
        }
        let round = self.round;
        self.forwards
            .retain(|_, f| round < f.received + NACK_ROUNDS + RELAY_ROUNDS);
        let keep = u64::from(self.config.max_probe_rounds) + NACK_ROUNDS + RELAY_ROUNDS;
        self.ended.retain(|_, &mut (_, sent)| round < sent + keep);
        self.collect_graves();
        self.take_output()
    }

    /// Handles a message from worker `from`. `from` is the peer ID the link
    /// authenticated, not a claim inside the message.
    pub fn receive(&mut self, from: WorkerId, message: Message) -> Output {
        self.init();
        if from == self.id {
            return self.take_output();
        }
        let heartbeat = message.heartbeat();
        let ack = matches!(message, Message::Ack { .. });
        // A newcomer's own record and a full list come first: then its
        // heartbeat counts as one of a known member's.
        let late = matches!(message, Message::Join { .. } | Message::Sync { .. });
        if !late {
            self.heard(from, heartbeat, ack);
        }
        match message {
            Message::Ping {
                seq,
                target,
                digest,
                gossip,
                ..
            } => {
                if target == self.id {
                    // A prober that believes something old about this
                    // member (typically a suspicion it already refuted)
                    // gets the current record straight back.
                    let outdated = gossip.iter().any(|u| {
                        u.id == self.id
                            && (u.incarnation < self.incarnation || u.status != Status::Alive)
                    });
                    self.apply_all(gossip);
                    let mut reply = self.gossip(Some(from));
                    if outdated && !self.left && !reply.iter().any(|u| u.id == self.id) {
                        reply.insert(0, self.self_update());
                    }
                    // A prober that this member holds dead or gone, such
                    // as one from the other side of a healed partition,
                    // learns so, and refutes it.
                    if let Some(r) = self.members.get(&from)
                        && !r.status.in_view()
                    {
                        reply.insert(0, self.update_of(from, r));
                    }
                    let own = self.digest;
                    self.send(
                        from,
                        Message::Ack {
                            heartbeat: 0,
                            seq,
                            digest: own,
                            gossip: reply,
                        },
                    );
                    self.compare_digest(from, digest);
                }
            }
            Message::PingReq {
                seq,
                target,
                target_addr,
                gossip,
                ..
            } => {
                self.apply_all(gossip);
                if target != self.id {
                    let own = self.next_seq();
                    self.forwards.insert(
                        own,
                        Forward {
                            requester: from,
                            seq,
                            target,
                            received: self.round,
                            nacked: false,
                        },
                    );
                    let gossip = self.gossip(Some(target));
                    self.out.messages.push(Outgoing {
                        to: Some(target),
                        addr: Some(target_addr),
                        message: Message::Ping {
                            heartbeat: 0,
                            seq: own,
                            target,
                            digest: self.digest,
                            gossip,
                        },
                    });
                }
            }
            Message::Ack {
                seq,
                digest,
                gossip,
                ..
            } => {
                let was_in = self.in_view(from);
                self.apply_all(gossip);
                if !was_in && self.in_view(from) && !self.left {
                    // An ack brought its sender back: it answered an
                    // attempt at a lost member. The two lists may differ
                    // in many members, as after a partition: exchange
                    // them in full at once.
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
                self.compare_digest(from, digest);
                if let Some(p) = self.probes.get(&seq) {
                    // A direct answer measures the rounds an ack takes to
                    // the target's cluster, whether or not helpers were asked
                    // meanwhile: their answers carry their own numbers.
                    let sample = (from == p.target).then(|| self.round - p.sent);
                    let target = p.target;
                    if let Some(rounds) = sample {
                        self.learn_rounds(target, rounds);
                    }
                    self.answered(seq);
                } else if self
                    .ended
                    .get(&seq)
                    .is_some_and(|&(target, _)| target == from)
                {
                    let (target, sent) = self.ended.remove(&seq).expect("an ended probe");
                    self.learn_rounds(target, self.round - sent);
                } else if let Some(f) = self.forwards.remove(&seq) {
                    let gossip = self.gossip(Some(f.requester));
                    let digest = self.digest;
                    self.send(
                        f.requester,
                        Message::Ack {
                            heartbeat: 0,
                            seq: f.seq,
                            digest,
                            gossip,
                        },
                    );
                }
            }
            Message::Nack { seq, .. } => {
                let concluded = self.probes.get_mut(&seq).and_then(|p| {
                    let ind = p.indirect.as_mut()?;
                    if !ind.helpers.contains(&from) {
                        return None;
                    }
                    ind.nacks.insert(from);
                    (ind.nacks.len() >= ind.need).then_some(p.target)
                });
                if let Some(target) = concluded {
                    // The controls answered and the target did not: it
                    // missed the probe.
                    self.end_probe(seq);
                    self.miss(target);
                }
            }
            Message::Join { member, .. } => {
                if !self.left && member.id == from && member.status == Status::Alive {
                    let addr = member.addr.clone();
                    self.apply(member);
                    let members = self.full_state();
                    self.out.messages.push(Outgoing {
                        to: Some(from),
                        addr: Some(addr),
                        message: Message::Sync {
                            heartbeat: 0,
                            members,
                            reply: false,
                        },
                    });
                }
            }
            Message::Sync { members, reply, .. } => {
                // The list a newcomer receives repeats what everyone else
                // knows: it passes on only the failure news in it.
                self.quiet = !self.joined;
                self.apply_list(from, members);
                self.quiet = false;
                if !self.left {
                    self.joined = true;
                    self.join = None;
                    if reply {
                        let members = self.full_state();
                        self.send(
                            from,
                            Message::Sync {
                                heartbeat: 0,
                                members,
                                reply: false,
                            },
                        );
                    }
                }
            }
            Message::Gossip { gossip, .. } => self.apply_all(gossip),
        }
        if late {
            self.heard(from, heartbeat, false);
        }
        self.take_output()
    }

    /// Decodes `bytes` and handles the message, as [`receive`](Self::receive).
    pub fn receive_bytes(&mut self, from: WorkerId, bytes: &[u8]) -> Result<Output, DecodeError> {
        let message = decode(bytes)?;
        Ok(self.receive(from, message))
    }

    fn init(&mut self) {
        if !self.started {
            self.started = true;
            self.last_fresh = self.round;
            // A random phase keeps members from exchanging lists in
            // lockstep.
            let sync = u64::from(self.config.sync_rounds.max(1));
            self.next_sync = self.round + sync + self.stream(Purpose::SyncPhase).below(sync);
        }
    }

    /// Hands out what the last call produced, every message stamped with
    /// this member's heartbeat.
    fn take_output(&mut self) -> Output {
        let mut out = std::mem::take(&mut self.out);
        for o in &mut out.messages {
            o.message.set_heartbeat(self.round);
        }
        out
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn self_update(&self) -> Update {
        Update {
            id: self.id,
            incarnation: self.incarnation,
            status: if self.left {
                Status::Left
            } else {
                Status::Alive
            },
            addr: self.addr.clone(),
            meta: self.meta.clone(),
            accuser: None,
        }
    }

    fn update_of(&self, id: WorkerId, r: &Record) -> Update {
        Update {
            id,
            incarnation: r.incarnation,
            status: r.status,
            addr: r.addr.clone(),
            meta: r.meta.clone(),
            accuser: None,
        }
    }

    fn full_state(&self) -> Vec<Update> {
        let mut all = Vec::with_capacity(self.members.len() + 1);
        all.push(self.self_update());
        all.extend(self.members.iter().map(|(&id, r)| self.update_of(id, r)));
        all
    }

    fn send(&mut self, to: WorkerId, message: Message) {
        let addr = self.members.get(&to).map(|r| r.addr.clone());
        self.out.messages.push(Outgoing {
            to: Some(to),
            addr,
            message,
        });
    }

    fn retry_join(&mut self) {
        let member = self.self_update();
        let round = self.round;
        let wait = u64::from(self.config.join_rounds.max(1));
        let Some(j) = &mut self.join else { return };
        let addr = j.seeds[j.next].clone();
        j.next = (j.next + 1) % j.seeds.len();
        j.retry_at = round + wait;
        j.last = Some(addr.clone());
        self.out.messages.push(Outgoing {
            to: None,
            addr: Some(addr),
            message: Message::Join {
                heartbeat: 0,
                member,
            },
        });
    }

    /// Rumors for one message. A message to a suspected member carries the
    /// suspicion first, so the member can refute it at once. Then comes
    /// this member's news about itself (its arrival, a refutation, new
    /// metadata), which nobody else can vouch for and which must not be
    /// crowded out when many members join at once.
    fn gossip(&mut self, to: Option<WorkerId>) -> Vec<Update> {
        let mut gossip = Vec::new();
        if let Some(r) = to.and_then(|id| self.members.get(&id).map(|r| (id, r)))
            && r.1.status == Status::Suspect
        {
            gossip.push(self.update_of(r.0, r.1));
        }
        let max = self.config.max_piggyback.saturating_sub(gossip.len());
        let limit = self.config.retransmit_limit(self.len());
        self.rumors.take(max, limit, self.id, &mut gossip);
        gossip
    }

    /// A message from `from` carried heartbeat `heartbeat`. A fresh one is
    /// progress: it counts for every running suspicion of another member,
    /// and it is evidence of life for `from` itself. `ack` says whether the
    /// message is an ack, which ends its probe by itself.
    fn heard(&mut self, from: WorkerId, heartbeat: u64, ack: bool) {
        let round = self.round;
        let Some(r) = self.members.get_mut(&from) else {
            return;
        };
        if !r.status.in_view() || (r.beat_at == r.incarnation && heartbeat <= r.beat) {
            return;
        }
        r.beat = heartbeat;
        r.beat_at = r.incarnation;
        self.progress += 1;
        self.last_fresh = round;
        // The target of a running probe made progress: it is alive, whether
        // or not its ack arrives.
        if !ack {
            let running: Vec<u64> = self
                .probes
                .iter()
                .filter(|(_, p)| p.target == from)
                .map(|(&seq, _)| seq)
                .collect();
            for seq in running {
                self.answered(seq);
            }
        }
        // A helper that waits on `from` for another member vouches for it.
        let vouched: Vec<u64> = self
            .forwards
            .iter()
            .filter(|(_, f)| f.target == from)
            .map(|(&own, _)| own)
            .collect();
        for own in vouched {
            let f = self.forwards.remove(&own).expect("a forward");
            let gossip = self.gossip(Some(f.requester));
            let digest = self.digest;
            self.send(
                f.requester,
                Message::Ack {
                    heartbeat: 0,
                    seq: f.seq,
                    digest,
                    gossip,
                },
            );
        }
        let q = self.config.witnesses;
        for (&id, s) in &mut self.suspects {
            if id == from {
                s.restart();
                continue;
            }
            if !s.counted {
                s.progress += 1;
                s.counted = true;
            }
            if s.witnesses.len() < q {
                s.witnesses.insert(from);
            }
        }
        // A suspect that talks to this member hears of its suspicion.
        if let Some(r) = self.members.get(&from)
            && r.status == Status::Suspect
        {
            let update = self.update_of(from, r);
            self.send(
                from,
                Message::Gossip {
                    heartbeat: 0,
                    gossip: vec![update],
                },
            );
        }
    }

    /// In a view with nobody to witness a suspicion (this member and the
    /// suspect only), this member's own rounds are the progress.
    fn own_progress(&mut self) {
        if self.config.witnesses_in(self.len()) > 0 || self.suspects.is_empty() {
            return;
        }
        for s in self.suspects.values_mut() {
            s.progress += 1;
        }
    }

    /// Moves running probes on: an unanswered direct probe asks helpers,
    /// and a probe whose helpers did not answer in time ends inconclusive.
    fn run_probes(&mut self) {
        let round = self.round;
        let mut escalate = Vec::new();
        let mut inconclusive = Vec::new();
        for (&seq, p) in &self.probes {
            match &p.indirect {
                None if round >= p.due => escalate.push(seq),
                Some(ind) if round >= ind.give_up => inconclusive.push(seq),
                _ => {}
            }
        }
        for seq in escalate {
            self.escalate(seq);
        }
        for seq in inconclusive {
            self.inconclusive(seq);
        }
    }

    /// The direct phase of probe `seq` ended without an ack: asks helpers
    /// to probe the target, or, with nobody to ask, counts a direct miss.
    fn escalate(&mut self, seq: u64) {
        let Some(target) = self.probes.get(&seq).map(|p| p.target) else {
            return;
        };
        let addr = self.members.get(&target).map(|r| r.addr.clone());
        let Some(target_addr) = addr else {
            self.probes.remove(&seq);
            return;
        };
        let k = self.config.indirect_checks;
        let helpers = self.pick_helpers(k, self.config.controls, target);
        if helpers.is_empty() {
            // Nobody to compare with: own rounds only.
            self.probes.remove(&seq);
            let misses = self.alone.entry(target).or_default();
            *misses += 1;
            if *misses >= self.config.alone_misses {
                self.alone.remove(&target);
                self.miss(target);
            }
            return;
        }
        let mut vouching = BTreeSet::new();
        for &helper in &helpers {
            let gossip = self.gossip(Some(helper));
            self.send(
                helper,
                Message::PingReq {
                    heartbeat: 0,
                    seq,
                    target,
                    target_addr: target_addr.clone(),
                    gossip,
                },
            );
            if self.vouches(helper) {
                vouching.insert(helper);
            }
        }
        let need = self.config.controls.min(helpers.len());
        // Helpers nack within two of their rounds; the nacks then travel.
        let give_up = self.round + NACK_ROUNDS + 1 + u64::from(self.health);
        if let Some(p) = self.probes.get_mut(&seq) {
            p.indirect = Some(Indirect {
                helpers: helpers.into_iter().collect(),
                nacks: BTreeSet::new(),
                need,
                vouching,
                give_up,
            });
        }
    }

    /// Removes probe `seq`, keeping what a late direct ack needs if the
    /// direct phase is over.
    fn end_probe(&mut self, seq: u64) -> Option<Probe> {
        let p = self.probes.remove(&seq)?;
        if p.indirect.is_some() {
            self.ended.insert(seq, (p.target, p.sent));
        }
        Some(p)
    }

    /// Probe `seq` got neither an ack nor enough nacks: it accuses nobody.
    /// Missing nacks from helpers that vouch for this member point at its
    /// own links or processing, and count against its health.
    fn inconclusive(&mut self, seq: u64) {
        let Some(p) = self.end_probe(seq) else {
            return;
        };
        let missing = p.indirect.map_or(0, |ind| {
            ind.vouching
                .iter()
                .filter(|h| !ind.nacks.contains(h))
                .count()
        });
        self.adjust_health((missing as i32).max(1));
        // A check of an unconfirmed suspect that ended inconclusive is
        // tried again: the verdict waits for a check that concludes.
        if self.suspects.get(&p.target).is_some_and(|s| s.checking)
            && !self.urgent.contains(&p.target)
        {
            self.urgent.push_back(p.target);
        }
    }

    /// The target of probe `seq` answered, or was heard from.
    fn answered(&mut self, seq: u64) {
        let Some(p) = self.end_probe(seq) else {
            return;
        };
        self.adjust_health(-1);
        self.alone.remove(&p.target);
        // The suspect answered: it is alive, whatever the gossip says.
        if let Some(s) = self.suspects.get_mut(&p.target) {
            s.restart();
        }
    }

    /// Starts this round's probes: one out of turn, of a suspect this member
    /// checks or observes, and the regular one from the round-robin list
    /// when it is due. A member is never probed twice at once.
    fn start_probes(&mut self) {
        if let Some(target) = self.next_urgent().or_else(|| self.next_confirm()) {
            self.probe(target);
        }
        if self.round >= self.next_probe {
            self.next_probe = self.round + 1 + u64::from(self.health);
            if let Some(target) = self.next_target() {
                self.probe(target);
            }
        }
    }

    fn probe(&mut self, target: WorkerId) {
        if self.probes.values().any(|p| p.target == target) {
            return;
        }
        let seq = self.next_seq();
        let gossip = self.gossip(Some(target));
        let digest = self.digest;
        self.send(
            target,
            Message::Ping {
                heartbeat: 0,
                seq,
                target,
                digest,
                gossip,
            },
        );
        let rounds = self.rounds_of(target) + self.health;
        self.probes.insert(
            seq,
            Probe {
                target,
                sent: self.round,
                due: self.round + u64::from(rounds),
                indirect: None,
            },
        );
    }

    /// Sends the nacks that are due: helpers whose ping got no ack within a
    /// full round of their own.
    fn send_nacks(&mut self) {
        let round = self.round;
        let due: Vec<(WorkerId, u64)> = self
            .forwards
            .values_mut()
            .filter(|f| !f.nacked && round >= f.received + NACK_ROUNDS)
            .map(|f| {
                f.nacked = true;
                (f.requester, f.seq)
            })
            .collect();
        for (requester, seq) in due {
            self.send(requester, Message::Nack { heartbeat: 0, seq });
        }
    }

    fn adjust_health(&mut self, delta: i32) {
        if self.config.awareness() {
            let max = self.config.awareness_max as i64 - 1;
            self.health = (self.health as i64 + delta as i64).clamp(0, max) as u32;
        }
    }

    /// The direct phase for a member of `cluster`, before the local health
    /// score: configured, learned, or the default.
    fn base_rounds(&self, cluster: &str) -> u32 {
        if let Some(&r) = self.config.cluster_rounds.get(cluster) {
            return r.max(1);
        }
        match self.rtt.get(cluster) {
            Some(r) if self.config.learn_rounds => r
                .rounds()
                .clamp(self.config.probe_rounds, self.config.max_probe_rounds),
            _ => self.config.probe_rounds,
        }
    }

    /// The direct phase for member `id`, before the local health score.
    fn rounds_of(&self, id: WorkerId) -> u32 {
        self.base_rounds(self.cluster_of(id))
    }

    /// Adds a sample for `id`'s cluster: an ack that took `rounds` rounds.
    fn learn_rounds(&mut self, id: WorkerId, rounds: u64) {
        if !self.config.learn_rounds {
            return;
        }
        let sample = rounds as f64;
        let key = self.members.get(&id).map_or("", |r| cluster(&r.meta));
        match self.rtt.get_mut(key) {
            Some(r) => r.add(sample),
            None => {
                let key = key.to_string();
                self.rtt.insert(key, Rtt::new(sample));
            }
        }
    }

    /// The cluster of member `id`, "" if it has none or is unknown.
    fn cluster_of(&self, id: WorkerId) -> &str {
        self.members.get(&id).map_or("", |r| cluster(&r.meta))
    }

    /// Whether probing follows clusters: cluster awareness is on and this member
    /// has a cluster.
    fn clustered(&self) -> bool {
        self.config.cluster_aware && self.meta.contains_key(CLUSTER_KEY)
    }

    /// Whether a member belongs to the remote ring: probing follows clusters
    /// and the member is not in this member's cluster.
    fn is_remote(&self, r: &Record) -> bool {
        self.clustered() && r.meta.get(CLUSTER_KEY) != self.meta.get(CLUSTER_KEY)
    }

    /// Whether a missing nack from `helper` counts against this member's
    /// health: always without cluster awareness, otherwise only from helpers
    /// in its own cluster. A helper in another cluster may be cut off together
    /// with the target, so its silence says nothing about this member.
    fn vouches(&self, helper: WorkerId) -> bool {
        !self.clustered()
            || self
                .members
                .get(&helper)
                .is_some_and(|r| !self.is_remote(r))
    }

    /// Up to `count` alive members to probe `target` indirectly. Without
    /// cluster awareness, any. With it, for a target in another cluster: up to
    /// `count - controls` from the target's cluster, which reach it over short
    /// links, and the rest from this member's own cluster, which answer
    /// whether or not the target's whole cluster is gone; for a target in
    /// this member's cluster, members of that cluster. Any other members fill up
    /// the rest.
    fn pick_helpers(&mut self, count: usize, controls: usize, target: WorkerId) -> Vec<WorkerId> {
        let alive = |id: WorkerId, r: &Record| id != target && r.status == Status::Alive;
        let target_cluster = self
            .members
            .get(&target)
            .and_then(|r| r.meta.get(CLUSTER_KEY))
            .filter(|_| self.config.cluster_aware)
            .cloned();
        let mut rng = self.stream(Purpose::ProbeHelpers);
        let Some(ts) = target_cluster else {
            return sample(&self.members, &mut rng, count, alive);
        };
        let mine = self.meta.get(CLUSTER_KEY).cloned();
        let mut picked = if let Some(mine) = mine.as_ref().filter(|m| **m != ts) {
            let near = count.saturating_sub(controls);
            let mut picked = sample(&self.members, &mut rng, near, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(&ts)
            });
            let want = count - picked.len();
            picked.extend(sample(&self.members, &mut rng, want, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(mine)
            }));
            picked
        } else {
            sample(&self.members, &mut rng, count, |id, r| {
                alive(id, r) && r.meta.get(CLUSTER_KEY) == Some(&ts)
            })
        };
        if picked.len() < count {
            let want = count - picked.len();
            let taken = picked.clone();
            picked.extend(sample(&self.members, &mut rng, want, |id, r| {
                alive(id, r) && !taken.contains(&id)
            }));
        }
        picked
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
        if self.left || digest == self.digest {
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

    /// A suspect this member observes, to be probed out of turn: it is
    /// still suspected, and this member has not accused it itself.
    fn next_confirm(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.confirm.pop_front() {
            if self
                .suspects
                .get(&id)
                .is_some_and(|s| !s.checking && !s.accusers.contains(&self.id))
            {
                return Some(id);
            }
        }
        None
    }

    /// A member that hears of a new suspicion probes the suspect out of
    /// turn if it is one of the suspect's observers. Each suspicion thus
    /// gets `K` extra probes in all, from the same members on every view,
    /// whatever the size of the cluster, and never a flood of pings at
    /// one member.
    fn maybe_observe(&mut self, id: WorkerId) {
        if self.observers_of(id).contains(&self.id) {
            self.confirm.push_back(id);
        }
    }

    /// A suspect whose progress ran out unconfirmed, to be probed out of
    /// turn.
    fn next_urgent(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.urgent.pop_front() {
            if self.suspects.get(&id).is_some_and(|s| s.checking) {
                return Some(id);
            }
        }
        None
    }

    /// The next member to probe. Without cluster awareness, from one
    /// shuffled round-robin list of all members: each member is probed
    /// once per pass. With it, from
    /// two such lists, one of this member's cluster and one of the others,
    /// alternating so that a share `cross_cluster_share` of probes crosses
    /// clusters. When one list is empty, the other is used.
    fn next_target(&mut self) -> Option<WorkerId> {
        if !self.clustered() {
            return self.next_in(false);
        }
        self.cross_credit += self.config.cross_cluster_share.clamp(0.0, 1.0);
        let remote = self.cross_credit >= 1.0;
        if remote {
            self.cross_credit -= 1.0;
        }
        self.next_in(remote).or_else(|| self.next_in(!remote))
    }

    /// The next target from the remote or the local ring, rebuilding it
    /// with a new shuffle when a pass is over.
    fn next_in(&mut self, remote: bool) -> Option<WorkerId> {
        let fits = |m: &Self, r: &Record| r.status.in_view() && m.is_remote(r) == remote;
        loop {
            let ring = if remote { &self.remote } else { &self.local };
            if ring.pos >= ring.order.len() {
                let mut order: Vec<WorkerId> = self
                    .members
                    .iter()
                    .filter(|(_, r)| fits(self, r))
                    .map(|(&id, _)| id)
                    .collect();
                self.stream(Purpose::ProbeRing).shuffle(&mut order);
                let empty = order.is_empty();
                let ring = if remote {
                    &mut self.remote
                } else {
                    &mut self.local
                };
                *ring = Ring { order, pos: 0 };
                if empty {
                    return None;
                }
            }
            let ring = if remote {
                &mut self.remote
            } else {
                &mut self.local
            };
            let id = ring.order[ring.pos];
            ring.pos += 1;
            if self.members.get(&id).is_some_and(|r| fits(self, r)) {
                return Some(id);
            }
        }
    }

    /// Puts a member that entered the view at a random place in the rest of
    /// the current pass of its ring.
    fn add_to_order(&mut self, id: WorkerId) {
        let remote = self.members.get(&id).is_some_and(|r| self.is_remote(r));
        let mut rng = self.stream(Purpose::ProbeInsert);
        let ring = if remote {
            &mut self.remote
        } else {
            &mut self.local
        };
        ring.order.push(id);
        let last = ring.order.len() - 1;
        let j = ring.pos + rng.index(ring.order.len() - ring.pos);
        ring.order.swap(j, last);
    }

    /// Up to `count` distinct random members that are alive (not suspected),
    /// never `except`.
    fn pick_alive(&mut self, count: usize, except: Option<WorkerId>) -> Vec<WorkerId> {
        let mut rng = self.stream(Purpose::Peers);
        sample(&self.members, &mut rng, count, |id, r| {
            r.status == Status::Alive && Some(id) != except
        })
    }

    /// Moves a known member to `status` at `incarnation`, keeping the view
    /// count, the epoch, the suspicions and the tombstones right.
    fn set_status(&mut self, id: WorkerId, incarnation: u64, status: Status) {
        let r = self
            .members
            .get_mut(&id)
            .expect("set_status on a known member");
        let was_in = r.status.in_view();
        r.status = status;
        r.incarnation = incarnation;
        if was_in != status.in_view() {
            if was_in {
                self.in_view -= 1;
            } else {
                self.in_view += 1;
                self.add_to_order(id);
            }
            self.view_changed(id);
        }
        if status != Status::Suspect {
            self.suspects.remove(&id);
        }
        if !status.in_view() {
            self.alone.remove(&id);
            self.graves.push_back((self.progress, id, incarnation));
        }
        match status {
            Status::Dead if was_in => {
                let r = &self.members[&id];
                // Each member starts at a phase of its own, so the attempts
                // at one lost member spread over the rounds.
                let every = u64::from(self.config.rejoin_rounds.max(1));
                let lost = Lost {
                    addr: r.addr.clone(),
                    meta: r.meta.clone(),
                    incarnation,
                    since: self.round,
                    next: self.round + 1 + mix(mix(id) ^ self.id) % every,
                };
                self.lost.insert(id, lost);
            }
            Status::Dead => {}
            Status::Alive | Status::Suspect | Status::Left => {
                self.lost.remove(&id);
            }
        }
    }

    /// `id` missed a probe of this member's: this member accuses it, tells
    /// its observers, or counts a failed check of its own.
    fn miss(&mut self, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if !r.status.in_view() {
            return;
        }
        if let Some(s) = self.suspects.get_mut(&id)
            && s.checking
        {
            s.failed_checks += 1;
            if s.failed_checks >= CHECKS {
                self.confirm_dead(id);
            } else {
                self.urgent.push_back(id);
            }
            return;
        }
        let incarnation = r.incarnation;
        let first = r.status == Status::Alive;
        if !self.accuse(id, incarnation, Some(self.id)) {
            return;
        }
        let update = Update {
            accuser: Some(self.id),
            ..self.update_of(id, &self.members[&id])
        };
        self.rumors.push(update.clone(), Class::Failure);
        // The first accuser tells the suspect's observers directly; later
        // confirmations reach them as rumors.
        if first {
            for observer in self.observers_of(id) {
                if observer != self.id {
                    self.send(
                        observer,
                        Message::Gossip {
                            heartbeat: 0,
                            gossip: vec![update.clone()],
                        },
                    );
                }
            }
        }
    }

    /// Records that `accuser` suspects member `id` at `incarnation`: starts
    /// a suspicion, or adds a confirmation to the running one. Returns
    /// whether anything changed, so that the news is passed on.
    fn accuse(&mut self, id: WorkerId, incarnation: u64, accuser: Option<WorkerId>) -> bool {
        let Some(r) = self.members.get(&id) else {
            return false;
        };
        let (status, current) = (r.status, r.incarnation);
        let fresh = match status {
            Status::Alive => incarnation >= current,
            Status::Suspect => incarnation > current,
            Status::Dead | Status::Left => false,
        };
        if fresh {
            self.set_status(id, incarnation, Status::Suspect);
            self.suspects.insert(
                id,
                Suspicion {
                    accusers: accuser.into_iter().collect(),
                    ..Suspicion::default()
                },
            );
            if status == Status::Alive {
                self.out.events.push(Event::Suspected(id));
            }
            if accuser != Some(self.id) {
                self.maybe_observe(id);
            }
            return true;
        }
        if status != Status::Suspect || incarnation != current {
            return false;
        }
        let (Some(accuser), Some(s)) = (accuser, self.suspects.get_mut(&id)) else {
            return false;
        };
        s.accusers.insert(accuser)
    }

    /// Gives the verdict on suspect `id`, at this member's own round, once
    /// the others made enough progress while the suspicion stood: dead if it is confirmed;
    /// otherwise this member probes the suspect itself first, and declares
    /// it dead only if [`CHECKS`] such probes in a row miss. A suspect that
    /// refuted the suspicion answers the probe with its new incarnation,
    /// which reaches members that missed the refutation.
    fn verdict(&mut self, id: WorkerId) {
        let n = self.len();
        let Some(s) = self.suspects.get(&id) else {
            return;
        };
        if s.checking || s.witnesses.len() < self.config.witnesses_in(n) {
            return;
        }
        let confirmations = s.accusers.len().saturating_sub(1);
        if s.progress < self.config.suspicion_rounds_after(n, confirmations) {
            return;
        }
        if s.accusers.len() >= self.config.confirmations_in(n) {
            self.confirm_dead(id);
            return;
        }
        let s = self.suspects.get_mut(&id).expect("a suspicion");
        s.checking = true;
        s.failed_checks = 0;
        self.urgent.push_back(id);
    }

    /// Declares a suspect dead.
    fn confirm_dead(&mut self, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if r.status != Status::Suspect {
            return;
        }
        let incarnation = r.incarnation;
        self.set_status(id, incarnation, Status::Dead);
        let update = self.update_of(id, &self.members[&id]);
        self.rumors.push(update, Class::Failure);
        self.out.events.push(Event::Died(id));
    }

    fn apply_all(&mut self, updates: Vec<Update>) {
        for u in updates {
            self.apply(u);
        }
    }

    /// Merges a full member list from `from`. A list may come from the
    /// other side of a healed partition, whose dead verdicts were given
    /// without this member's side: a member that this one holds alive, at
    /// the incarnation the list declares dead or a higher one, is only
    /// suspected on the list's word, accused by `from`. If it is alive it
    /// refutes, which both sides accept; if not, the suspicion ends in a
    /// verdict as any other. Gossip, unlike a list, carries verdicts as
    /// they are given, and they apply at once.
    fn apply_list(&mut self, from: WorkerId, updates: Vec<Update>) {
        for u in updates {
            let alive = self
                .members
                .get(&u.id)
                .is_some_and(|r| r.status == Status::Alive && u.incarnation >= r.incarnation);
            if u.status == Status::Dead && alive {
                self.apply(Update {
                    status: Status::Suspect,
                    accuser: Some(from),
                    ..u
                });
            } else {
                self.apply(u);
            }
        }
    }

    /// Whether member `id` is in this member's view.
    fn in_view(&self, id: WorkerId) -> bool {
        self.members.get(&id).is_some_and(|r| r.status.in_view())
    }

    /// Tries one lost member that is due, if this member is one of those
    /// that try it: about `observers` of the members of each view, chosen
    /// by a fixed hash of both ids, so that the attempts at one lost member
    /// stay few however large the view. The attempt is a ping that carries
    /// what this member believes about the target (dead), so that a target
    /// that is alive refutes it in its ack, and this member's own record.
    /// Lost members are forgotten after `lost_rounds` rounds.
    fn rejoin(&mut self) {
        if self.lost.is_empty() || !self.joined {
            return;
        }
        let round = self.round;
        let keep = self.config.lost_rounds;
        self.lost
            .retain(|_, l| round < l.since.saturating_add(keep));
        let every = u64::from(self.config.rejoin_rounds.max(1));
        let (me, n, k) = (self.id, self.len(), self.config.observers);
        let mut pick: Option<(u64, WorkerId)> = None;
        for (&id, l) in &mut self.lost {
            if round < l.next {
                continue;
            }
            if !tries(me, id, k, n) {
                l.next = round + every;
                continue;
            }
            if pick.is_none_or(|p| (l.next, id) < p) {
                pick = Some((l.next, id));
            }
        }
        let Some((_, id)) = pick else { return };
        let l = self.lost.get_mut(&id).expect("a lost member");
        l.next = round + every;
        let (addr, meta, incarnation) = (l.addr.clone(), l.meta.clone(), l.incarnation);
        let belief = match self.members.get(&id) {
            Some(r) => self.update_of(id, r),
            None => Update {
                id,
                incarnation,
                status: Status::Dead,
                addr: addr.clone(),
                meta,
                accuser: None,
            },
        };
        let seq = self.next_seq();
        let gossip = vec![belief, self.self_update()];
        self.out.messages.push(Outgoing {
            to: Some(id),
            addr: Some(addr),
            message: Message::Ping {
                heartbeat: 0,
                seq,
                target: id,
                digest: self.digest,
                gossip,
            },
        });
    }

    /// Merges one update into the member list. Updates that change
    /// anything are passed on as rumors.
    fn apply(&mut self, u: Update) {
        if u.id == self.id {
            self.apply_about_me(u);
            return;
        }
        let Some(r) = self.members.get(&u.id) else {
            match u.status {
                Status::Alive => {
                    self.members.insert(u.id, Record::new(&u));
                    self.lost.remove(&u.id);
                    self.in_view += 1;
                    self.view_changed(u.id);
                    self.add_to_order(u.id);
                    self.out.events.push(Event::Joined(u.id));
                    if !self.quiet {
                        self.rumors.push(u, Class::News);
                    }
                }
                Status::Dead | Status::Left => {
                    // Remember the verdict, so older gossip cannot add it.
                    self.graves.push_back((self.progress, u.id, u.incarnation));
                    if u.status == Status::Left {
                        self.lost.remove(&u.id);
                    }
                    self.members.insert(u.id, Record::new(&u));
                }
                // Not enough to add a member; its alive update or the next
                // full-list exchange will bring it.
                Status::Suspect => {}
            }
            return;
        };
        let (old_status, old_incarnation) = (r.status, r.incarnation);
        if u.status == Status::Suspect {
            if self.accuse(u.id, u.incarnation, u.accuser) {
                self.rumors.push(u, Class::Failure);
            }
            return;
        }
        let wins = u.incarnation > old_incarnation
            || (u.incarnation == old_incarnation && u.status.rank() > old_status.rank());
        if !wins {
            return;
        }
        let was_in = old_status.in_view();
        match u.status {
            Status::Alive => {
                let r = self.members.get_mut(&u.id).expect("known member");
                let changed = r.addr != u.addr || r.meta != u.meta;
                r.addr.clone_from(&u.addr);
                r.meta.clone_from(&u.meta);
                self.set_status(u.id, u.incarnation, Status::Alive);
                if !was_in {
                    self.out.events.push(Event::Joined(u.id));
                } else {
                    if old_status == Status::Suspect {
                        self.out.events.push(Event::Recovered(u.id));
                    }
                    if changed {
                        self.out.events.push(Event::Updated(u.id));
                    }
                }
            }
            Status::Suspect => unreachable!("handled above"),
            Status::Dead => {
                self.set_status(u.id, u.incarnation, Status::Dead);
                if was_in {
                    self.out.events.push(Event::Died(u.id));
                }
            }
            Status::Left => {
                self.set_status(u.id, u.incarnation, Status::Left);
                if was_in {
                    self.out.events.push(Event::Left(u.id));
                }
            }
        }
        let class = match u.status {
            Status::Alive if old_status == Status::Suspect => Class::Refutation,
            Status::Alive => Class::News,
            _ => Class::Failure,
        };
        if class != Class::News || !self.quiet {
            self.rumors.push(u, class);
        }
    }

    fn apply_about_me(&mut self, u: Update) {
        if self.left {
            return;
        }
        match u.status {
            Status::Alive => {
                // An alive update from an earlier life of this worker.
                let stale_info = u.addr != self.addr || u.meta != self.meta;
                if u.incarnation > self.incarnation
                    || (u.incarnation == self.incarnation && stale_info)
                {
                    self.incarnation = u.incarnation + 1;
                    self.rumors.push(self.self_update(), Class::News);
                }
            }
            Status::Suspect | Status::Dead | Status::Left => {
                if u.incarnation >= self.incarnation {
                    self.incarnation = u.incarnation + 1;
                    // Being suspected while alive hints that this member
                    // is slow to answer.
                    self.adjust_health(1);
                    self.rumors.push(self.self_update(), Class::Refutation);
                    self.out.events.push(Event::Refuted {
                        incarnation: self.incarnation,
                    });
                }
            }
        }
    }

    /// Forgets dead and left members once this member has observed
    /// `tombstone_heartbeats` fresh heartbeats since their burial.
    fn collect_graves(&mut self) {
        while let Some(&(at, id, incarnation)) = self.graves.front() {
            if self.progress < at + self.config.tombstone_heartbeats {
                break;
            }
            self.graves.pop_front();
            if self
                .members
                .get(&id)
                .is_some_and(|r| !r.status.in_view() && r.incarnation == incarnation)
            {
                self.members.remove(&id);
                self.rumors.remove(id);
            }
        }
    }
}

/// A fixed 64-bit mix of a member ID (the SplitMix64 finalizer). View
/// digests are the XOR of it over the members, so every worker computes the
/// same digest for the same member set, in any order; observers are ranked
/// by it too.
fn mix(id: WorkerId) -> u64 {
    let mut z = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Whether member `me`, in a view of `n` members, is one of the about `k`
/// that try lost member `id` again: those whose fixed hash with `id` falls
/// in the lowest `k / n` of its range. In a view of `k` members or fewer,
/// every member does.
fn tries(me: WorkerId, id: WorkerId, k: usize, n: usize) -> bool {
    let n = n.max(1) as u64;
    let k = k.max(1) as u64;
    k >= n || mix(mix(id) ^ me) < (u64::MAX / n).saturating_mul(k)
}

/// A member's cluster from its metadata, "" without one.
fn cluster(meta: &Meta) -> &str {
    meta.get(CLUSTER_KEY).map_or("", String::as_str)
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

fn member(id: WorkerId, r: &Record) -> Member<'_> {
    Member {
        id,
        incarnation: r.incarnation,
        status: r.status,
        addr: &r.addr,
        meta: &r.meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_draws(id: WorkerId, seed: u64) -> NodeDraws {
        NodeDraws::new(
            noxerve_placement::draw::DrawKey::derive(&seed.to_be_bytes()),
            id,
            1,
        )
    }

    fn new(id: WorkerId) -> Membership {
        Membership::new(
            id,
            format!("test://{id}"),
            Meta::new(),
            Config::default(),
            test_draws(id, 1),
        )
    }

    fn alive(id: WorkerId, incarnation: u64) -> Update {
        Update {
            id,
            incarnation,
            status: Status::Alive,
            addr: format!("test://{id}"),
            meta: Meta::new(),
            accuser: None,
        }
    }

    fn with(u: Update, status: Status) -> Update {
        Update { status, ..u }
    }

    fn gossip(heartbeat: u64, gossip: Vec<Update>) -> Message {
        Message::Gossip { heartbeat, gossip }
    }

    fn ack(heartbeat: u64, seq: u64) -> Message {
        Message::Ack {
            heartbeat,
            seq,
            digest: 0,
            gossip: vec![],
        }
    }

    fn nack(heartbeat: u64, seq: u64) -> Message {
        Message::Nack { heartbeat, seq }
    }

    /// Member 1, started alone, then told of members `others`.
    fn with_members(others: impl IntoIterator<Item = WorkerId>) -> Membership {
        let mut m = new(1);
        m.join([]);
        let all: Vec<Update> = others.into_iter().map(|id| alive(id, 0)).collect();
        let from = all[0].id;
        m.receive(from, gossip(0, all));
        m
    }

    /// Runs `rounds` rounds of `m`. Every message of a round goes to
    /// `answer`, whose answers (sender, message) `m` receives before its
    /// next round. The others run at the same pace: `answer` gets the
    /// round number to use as their heartbeat.
    fn drive(
        m: &mut Membership,
        rounds: u64,
        mut answer: impl FnMut(u64, &Outgoing) -> Vec<(WorkerId, Message)>,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        for _ in 0..rounds {
            let out = m.tick();
            events.extend(out.events);
            let round = m.round();
            let mut queue: VecDeque<Outgoing> = out.messages.into();
            while let Some(o) = queue.pop_front() {
                for (from, reply) in answer(round, &o) {
                    let out = m.receive(from, reply);
                    events.extend(out.events);
                    queue.extend(out.messages);
                }
            }
        }
        events
    }

    /// Everyone answers: pings with acks, ping-reqs with the target's ack.
    fn everyone_answers(round: u64, o: &Outgoing) -> Vec<(WorkerId, Message)> {
        match o.message {
            Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
            Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), ack(round, seq))],
            _ => vec![],
        }
    }

    #[test]
    fn join_through_any_member_returns_the_list() {
        let mut a = new(1);
        a.join([]);
        a.receive(3, gossip(0, vec![alive(3, 0)]));
        let mut b = new(2);
        let out = b.join(["test://1".to_string()]);
        assert_eq!(out.messages.len(), 1);
        assert_eq!(out.messages[0].addr.as_deref(), Some("test://1"));
        let out = a.receive(2, out.messages[0].message.clone());
        assert_eq!(out.events, vec![Event::Joined(2)]);
        let reply = out.messages[0].clone();
        assert_eq!(reply.to, Some(2));
        let out = b.receive(1, reply.message);
        assert!(b.is_joined());
        assert_eq!(out.events.len(), 2);
        assert_eq!(b.view().members(), &[1, 2, 3]);
        assert_eq!(a.view().members(), &[1, 2, 3]);
    }

    #[test]
    fn a_join_tries_the_next_address_after_its_rounds_or_at_once_when_unreachable() {
        let mut b = new(2);
        let seeds = ["test://1".to_string(), "test://3".to_string()];
        let out = b.join(seeds);
        let first = out.messages[0].addr.clone().expect("an address");
        // The next round: no answer yet, the other address.
        let out = b.tick();
        let joins: Vec<_> = out
            .messages
            .iter()
            .filter(|o| matches!(o.message, Message::Join { .. }))
            .collect();
        assert_eq!(joins.len(), 1);
        let second = joins[0].addr.clone().expect("an address");
        assert_ne!(first, second);
        // The link driver could not reach it: back to the first at once.
        let out = b.unreachable(&second);
        assert_eq!(out.messages[0].addr.as_deref(), Some(first.as_str()));
        // Reports about other addresses change nothing.
        assert!(b.unreachable("test://9").messages.is_empty());
    }

    /// A worker restarts with the same id, so with incarnation 0, while the
    /// group remembers its earlier life at a higher incarnation: alive, or
    /// declared dead. The list it gets back names its earlier life, and it
    /// refutes it with a higher incarnation, which brings it back.
    #[test]
    fn a_member_that_restarts_with_its_id_is_admitted_again() {
        for earlier in [Status::Alive, Status::Dead, Status::Left] {
            let mut a = new(1);
            a.join([]);
            let old = Update {
                addr: "test://old".into(),
                ..with(alive(2, 7), earlier)
            };
            a.receive(3, gossip(0, vec![old]));
            assert_eq!(a.view().members().contains(&2), earlier.in_view());

            let mut b = new(2);
            let out = b.join(["test://1".to_string()]);
            let out = a.receive(2, out.messages[0].message.clone());
            let out = b.receive(1, out.messages[0].message.clone());
            assert!(b.is_joined());
            assert_eq!(b.incarnation(), 8, "after {earlier:?}");
            assert!(out.events.contains(&Event::Joined(1)));
            // Its next message carries the refutation.
            let rumors = b.gossip(Some(1));
            let out = a.receive(2, gossip(1, rumors));
            assert!(a.view().members().contains(&2), "after {earlier:?}");
            assert_eq!(a.member(2).unwrap().addr, "test://2");
            assert_eq!(a.member(2).unwrap().incarnation, 8);
            if !earlier.in_view() {
                assert!(out.events.contains(&Event::Joined(2)));
            }
        }
    }

    #[test]
    fn precedence_follows_incarnation_then_status() {
        let mut m = new(1);
        m.join([]);
        m.receive(2, gossip(0, vec![alive(2, 5)]));
        let epoch = m.epoch();
        // Older news is ignored.
        m.receive(3, gossip(0, vec![with(alive(2, 4), Status::Dead)]));
        assert_eq!(m.status(2), Some(Status::Alive));
        // Same incarnation: suspect beats alive, alive does not undo it.
        let out = m.receive(3, gossip(0, vec![with(alive(2, 5), Status::Suspect)]));
        assert_eq!(out.events, vec![Event::Suspected(2)]);
        m.receive(3, gossip(0, vec![alive(2, 5)]));
        assert_eq!(m.status(2), Some(Status::Suspect));
        assert_eq!(m.epoch(), epoch, "a suspicion does not change the view");
        // A higher incarnation refutes.
        let out = m.receive(3, gossip(0, vec![alive(2, 6)]));
        assert_eq!(out.events, vec![Event::Recovered(2)]);
        // Dead is final for that incarnation, and leaves the view.
        let out = m.receive(3, gossip(0, vec![with(alive(2, 6), Status::Dead)]));
        assert_eq!(out.events, vec![Event::Died(2)]);
        assert_eq!(m.epoch(), epoch + 1);
        assert!(!m.view().contains(2));
        m.receive(3, gossip(0, vec![alive(2, 6)]));
        assert_eq!(m.status(2), Some(Status::Dead));
        // Unless the member comes back with a higher incarnation.
        let out = m.receive(3, gossip(0, vec![alive(2, 7)]));
        assert_eq!(out.events, vec![Event::Joined(2)]);
        assert_eq!(m.epoch(), epoch + 2);
    }

    #[test]
    fn a_suspicion_about_me_is_refuted() {
        let mut m = with_members([2]);
        let out = m.receive(
            2,
            Message::Ping {
                heartbeat: 4,
                seq: 9,
                target: 1,
                digest: 0,
                gossip: vec![with(alive(1, 0), Status::Suspect)],
            },
        );
        assert_eq!(out.events, vec![Event::Refuted { incarnation: 1 }]);
        let Message::Ack { seq: 9, gossip, .. } = &out.messages[0].message else {
            panic!("expected an ack, got {:?}", out.messages);
        };
        assert!(
            gossip.contains(&alive(1, 1)),
            "the ack carries the refutation"
        );
    }

    #[test]
    fn every_message_carries_the_heartbeat_and_a_fresh_one_counts_once() {
        let mut m = with_members([2, 3]);
        for _ in 0..3 {
            let out = m.tick();
            for o in &out.messages {
                assert_eq!(o.message.heartbeat(), m.round());
            }
        }
        assert_eq!(m.round(), 3);
        let before = m.progress();
        m.receive(2, gossip(5, vec![]));
        m.receive(2, gossip(5, vec![]));
        m.receive(2, gossip(4, vec![]));
        assert_eq!(m.progress(), before + 1, "one fresh heartbeat");
        assert_eq!(m.heartbeat_of(2), Some(5));
        m.receive(2, gossip(6, vec![]));
        m.receive(3, gossip(1, vec![]));
        assert_eq!(m.progress(), before + 3);
        // A member that restarted counts again from its new incarnation.
        m.receive(3, gossip(1, vec![alive(2, 1)]));
        m.receive(2, gossip(1, vec![]));
        assert_eq!(m.heartbeat_of(2), Some(1));
        assert_eq!(m.progress(), before + 4);
        // Unknown members count nothing.
        m.receive(9, gossip(100, vec![]));
        assert_eq!(m.progress(), before + 4);
    }

    #[test]
    fn nacks_make_a_missed_probe_conclusive() {
        let mut m = with_members(2..=5);
        let mut first = None;
        let events = drive(&mut m, 3, |round, o| match o.message {
            Message::Ping { target, .. } if first.is_none() || first == Some(target) => {
                first = Some(target);
                vec![]
            }
            Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
            Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
            _ => vec![],
        });
        let target = first.expect("a probe went out");
        assert!(events.contains(&Event::Suspected(target)), "{events:?}");
        assert_eq!(m.local_health(), 0);
    }

    #[test]
    fn a_probe_without_controls_accuses_nobody_and_raises_local_health() {
        let mut m = with_members(2..=5);
        // Nobody answers anything, helpers included: the fault may be this
        // member's own.
        let mut first = None;
        let events = drive(&mut m, 30, |_, o| {
            if let Message::Ping { target, seq, .. } = o.message
                && first.is_none()
            {
                first = Some((target, seq));
            }
            vec![]
        });
        let (target, seq) = first.expect("a probe went out");
        assert!(
            !events.iter().any(|e| matches!(e, Event::Suspected(_))),
            "{events:?}"
        );
        assert!(m.local_health() >= 3, "health {}", m.local_health());
        assert!(m.is_degraded());
        // One nack is not enough either: the controls are two.
        let mut m = with_members(2..=5);
        let mut nacked = false;
        let events = drive(&mut m, 30, |round, o| match o.message {
            Message::PingReq { seq, .. } if !nacked => {
                nacked = true;
                vec![(o.to.expect("helper"), nack(round, seq))]
            }
            _ => vec![],
        });
        assert!(nacked);
        assert!(!events.iter().any(|e| matches!(e, Event::Suspected(_))));
        // A late answer to the first probe brings no suspicion.
        let health = m.local_health();
        let out = m.receive(target, ack(100, seq));
        assert!(out.events.is_empty());
        assert!(m.local_health() <= health);
    }

    #[test]
    fn a_helper_nacks_after_a_full_round_of_its_own() {
        let mut m = with_members([2, 3]);
        let out = m.receive(
            2,
            Message::PingReq {
                heartbeat: 1,
                seq: 77,
                target: 3,
                target_addr: "test://3".into(),
                gossip: vec![],
            },
        );
        assert!(matches!(
            out.messages[0].message,
            Message::Ping { target: 3, .. }
        ));
        let nacks = |out: &Output| {
            out.messages
                .iter()
                .filter(|o| matches!(o.message, Message::Nack { seq: 77, .. }))
                .count()
        };
        // The round in which it arrived ends: not yet.
        assert_eq!(nacks(&m.tick()), 0);
        // A full round passed.
        let out = m.tick();
        assert_eq!(nacks(&out), 1);
        assert_eq!(
            out.messages.iter().find(|o| o.to == Some(2)).unwrap().to,
            Some(2)
        );
        assert_eq!(nacks(&m.tick()), 0, "once");
        // A late ack from the target is still relayed.
        let out = m.receive(3, ack(9, 2));
        assert!(
            out.messages
                .iter()
                .any(|o| o.to == Some(2) && matches!(o.message, Message::Ack { seq: 77, .. })),
            "{:?}",
            out.messages
        );
    }

    /// The driver hands over the messages that arrived before a round:
    /// however long the process stood still, an ack that waited in its
    /// queue counts, and no round is "late".
    #[test]
    fn answers_that_waited_in_the_queue_count() {
        let mut m = with_members([2, 3, 4]);
        let out = m.tick();
        let (target, seq) = out
            .messages
            .iter()
            .find_map(|o| match o.message {
                Message::Ping { target, seq, .. } => Some((target, seq)),
                _ => None,
            })
            .expect("a probe");
        // The process stops; the ack waits in its queue, then comes first.
        let out = m.receive(target, ack(50, seq));
        assert!(out.events.is_empty());
        let events = drive(&mut m, 10, everyone_answers);
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(m.local_health(), 0);
    }

    /// Hearing from the target in any message answers the probe: it made
    /// progress.
    #[test]
    fn a_fresh_heartbeat_from_the_target_answers_its_probe() {
        let mut m = with_members([2, 3, 4]);
        let out = m.tick();
        let target = out
            .messages
            .iter()
            .find_map(|o| match o.message {
                Message::Ping { target, .. } => Some(target),
                _ => None,
            })
            .expect("a probe");
        m.receive(target, gossip(1, vec![]));
        let events = drive(&mut m, 6, |round, o| match o.message {
            Message::Ping { target: t, .. } if t == target => vec![],
            Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
            Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
            _ => vec![],
        });
        // Its next probe (a pass later) may miss; the first one did not.
        assert!(
            events.iter().all(|e| *e != Event::Suspected(target)) || m.round() > 3,
            "{events:?}"
        );
    }

    #[test]
    fn a_silent_member_is_suspected_then_dead() {
        let mut m = with_members(2..=5);
        let mut asked = 0;
        let mut pinged = false;
        let events = drive(&mut m, 120, |round, o| match o.message {
            Message::Ping { target: 2, .. } => {
                pinged = true;
                vec![]
            }
            Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
            // Asked to help, the others cannot reach 2 either and say so.
            Message::PingReq { target: 2, seq, .. } => {
                asked += 1;
                vec![(o.to.expect("helper"), nack(round, seq))]
            }
            _ => vec![],
        });
        assert!(pinged);
        assert!(asked >= 1, "indirect probes went out");
        assert!(events.contains(&Event::Suspected(2)));
        assert!(events.contains(&Event::Died(2)));
        assert_eq!(m.view().members(), &[1, 3, 4, 5]);
        assert_eq!(
            m.local_health(),
            0,
            "every helper nacked: not this member's fault"
        );
    }

    #[test]
    fn a_confirmed_suspicion_waits_for_the_others_progress() {
        let mut m = with_members(2..=8);
        let n = m.len();
        let need = m.config().suspicion_rounds(n);
        assert_eq!(m.config().confirmations_in(n), 3);
        // Three accusers of 2's incarnation 0.
        for accuser in [3, 4, 5] {
            let u = Update {
                accuser: Some(accuser),
                ..with(alive(2, 0), Status::Suspect)
            };
            m.receive(accuser, gossip(0, vec![u]));
        }
        assert_eq!(m.status(2), Some(Status::Suspect));
        // However many rounds pass, without others' progress no verdict.
        let events = drive(&mut m, 50, |_, _| vec![]);
        assert!(!events.contains(&Event::Died(2)));
        // Many rounds with fresh heartbeats from one member are not
        // enough: they must come from `witnesses` members.
        for beat in 1..=need * 3 {
            m.receive(6, gossip(beat, vec![]));
            assert!(!m.tick().events.contains(&Event::Died(2)));
        }
        // Hearing from the suspect starts the count again.
        m.receive(2, gossip(1, vec![]));
        assert!(!m.tick().events.contains(&Event::Died(2)));
        // Many fresh heartbeats from three members in one round count once.
        for beat in 1..=need * 3 {
            m.receive(6 + beat % 3, gossip(1_000 + beat, vec![]));
        }
        assert!(!m.tick().events.contains(&Event::Died(2)));
        for beat in 2..need {
            m.receive(6 + beat % 3, gossip(2_000 + beat, vec![]));
            assert!(!m.tick().events.contains(&Event::Died(2)));
        }
        m.receive(6, gossip(3_000, vec![]));
        let out = m.tick();
        assert!(out.events.contains(&Event::Died(2)), "{:?}", out.events);
    }

    #[test]
    fn an_unconfirmed_suspicion_waits_longer_and_checks_first() {
        let c = Config::default();
        let n = 8;
        assert!(c.suspicion_rounds_after(n, 0) > c.suspicion_rounds_after(n, 1));
        assert!(c.suspicion_rounds_after(n, 1) > c.suspicion_rounds_after(n, 2));
        assert_eq!(c.suspicion_rounds_after(n, 2), c.suspicion_rounds(n));
        let mut m = with_members(2..=8);
        let u = Update {
            accuser: Some(3),
            ..with(alive(2, 0), Status::Suspect)
        };
        m.receive(3, gossip(0, vec![u]));
        let wait = c.suspicion_rounds_after(n, 0);
        // Every round brings fresh heartbeats from 6, 7 and 8; everyone
        // but 2 answers, and helpers nack the probes of 2.
        let mut probed = 0;
        let mut answer = |round: u64, o: &Outgoing| match o.message {
            Message::Ping { target: 2, .. } => {
                probed += 1;
                vec![]
            }
            Message::Ping { seq, target, .. } => vec![(target, ack(round, seq))],
            Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, seq))],
            _ => vec![],
        };
        let mut died = None;
        for round in 1..=wait + 12 {
            for id in 6..=8 {
                m.receive(id, gossip(10_000 + round, vec![]));
            }
            if drive(&mut m, 1, &mut answer).contains(&Event::Died(2)) {
                died = Some(round);
                break;
            }
        }
        // This member's own probes of 2 miss too, so it accuses 2 as well:
        // two accusers, not the three that confirm. The verdict waits for
        // the longer wait, and this member probed 2 itself before it.
        let died = died.expect("a verdict");
        assert!(died > c.suspicion_rounds_after(n, 1), "{died} rounds");
        assert!(wait > c.suspicion_rounds_after(n, 1));
        assert!(probed >= 2, "{probed}");
    }

    #[test]
    fn the_first_accuser_tells_the_observers_who_probe_out_of_turn() {
        let mut m = with_members(2..=12);
        let observers = m.observers_of(2);
        assert_eq!(observers.len(), m.config().observers);
        assert!(!observers.contains(&2));
        // Every member with the same view computes the same observers.
        let mut other = Membership::new(
            7,
            "test://7",
            Meta::new(),
            Config::default(),
            test_draws(7, 99),
        );
        other.join([]);
        let all: Vec<Update> = (1..=12).filter(|&i| i != 7).map(|i| alive(i, 0)).collect();
        other.receive(1, gossip(0, all));
        assert_eq!(other.observers_of(2), observers);
        // 1 accuses 2 and tells its observers.
        let mut told = BTreeSet::new();
        drive(&mut m, 6, |round, o| match &o.message {
            Message::Ping { target: 2, .. } => vec![],
            Message::Ping { seq, target, .. } => vec![(*target, ack(round, *seq))],
            Message::PingReq { seq, .. } => vec![(o.to.expect("helper"), nack(round, *seq))],
            Message::Gossip { gossip, .. }
                if gossip
                    .iter()
                    .any(|u| u.id == 2 && u.status == Status::Suspect) =>
            {
                told.insert(o.to.expect("an observer"));
                vec![]
            }
            _ => vec![],
        });
        if m.status(2) == Some(Status::Suspect) {
            let expected: BTreeSet<WorkerId> =
                observers.iter().copied().filter(|&o| o != 1).collect();
            assert_eq!(told, expected);
        }
        // An observer that hears the accusation probes the suspect in its
        // next round, out of turn.
        let observed = (2..=12)
            .find(|&s| other.observers_of(s).contains(&7))
            .expect("7 observes someone");
        let u = Update {
            accuser: Some(1),
            ..with(alive(observed, 0), Status::Suspect)
        };
        other.receive(1, gossip(1, vec![u]));
        let out = other.tick();
        assert!(
            out.messages
                .iter()
                .any(|o| matches!(o.message, Message::Ping { target, .. } if target == observed)),
            "{:?}",
            out.messages
        );
    }

    #[test]
    fn an_isolated_member_is_degraded_until_it_hears_progress() {
        let mut m = with_members([2, 3]);
        let rounds = u64::from(m.config().degraded_rounds);
        drive(&mut m, rounds - 1, |_, _| vec![]);
        assert!(!m.is_degraded());
        m.tick();
        assert!(m.is_degraded());
        m.receive(2, gossip(1, vec![]));
        assert!(!m.is_degraded());
    }

    #[test]
    fn a_group_of_two_counts_its_own_rounds() {
        let mut m = with_members([2]);
        let mut pings = 0;
        let events = drive(&mut m, 30, |_, o| {
            if matches!(o.message, Message::Ping { target: 2, .. }) {
                pings += 1;
            }
            assert!(!matches!(o.message, Message::PingReq { .. }));
            vec![]
        });
        let c = m.config();
        assert!(pings >= c.alone_misses);
        assert!(events.contains(&Event::Suspected(2)));
        assert!(events.contains(&Event::Died(2)), "{events:?}");
    }

    #[test]
    fn leaving_announces_itself() {
        let mut m = with_members([2]);
        let out = m.leave();
        assert!(m.has_left());
        assert!(!m.view().contains(1));
        let Message::Gossip { gossip: g, .. } = &out.messages[0].message else {
            panic!("expected gossip");
        };
        assert_eq!(g[0].status, Status::Left);
        let mut other = new(2);
        other.join([]);
        other.receive(1, gossip(0, vec![alive(1, 0)]));
        let out = other.receive(1, out.messages[0].message.clone());
        assert_eq!(out.events, vec![Event::Left(1)]);
    }

    #[test]
    fn tombstones_expire_after_the_others_progress() {
        let mut m = with_members([3, 4]);
        m.receive(3, gossip(0, vec![with(alive(2, 3), Status::Dead)]));
        assert_eq!(m.status(2), Some(Status::Dead));
        // Rounds alone do not expire it.
        drive(&mut m, 500, |_, _| vec![]);
        assert_eq!(m.status(2), Some(Status::Dead));
        for beat in 1..=m.config().tombstone_heartbeats {
            m.receive(3, gossip(beat, vec![]));
        }
        m.tick();
        assert_eq!(m.status(2), None);
    }

    /// The pings member `m` sends to `to` while it runs `rounds` rounds.
    fn pings_to(m: &mut Membership, to: WorkerId, rounds: u64) -> Vec<(u64, Vec<Update>)> {
        let mut pings = Vec::new();
        for _ in 0..rounds {
            for o in m.tick().messages {
                if let (Some(t), Message::Ping { gossip, .. }) = (o.to, o.message)
                    && t == to
                {
                    pings.push((m.round(), gossip));
                }
            }
        }
        pings
    }

    #[test]
    fn a_lost_member_is_tried_again_with_its_verdict() {
        let mut m = with_members([2, 3, 4]);
        m.receive(3, gossip(0, vec![with(alive(2, 3), Status::Dead)]));
        assert_eq!(m.lost().collect::<Vec<_>>(), [2]);
        let every = u64::from(m.config().rejoin_rounds);
        let pings = pings_to(&mut m, 2, 3 * every);
        // One attempt every `rejoin_rounds`, each carrying the verdict, so
        // that a member alive on the other side refutes it, and this
        // member's own record.
        assert_eq!(pings.len(), 3, "{pings:?}");
        assert!(pings.windows(2).all(|w| w[1].0 - w[0].0 == every));
        for (_, g) in &pings {
            assert_eq!(
                (g[0].id, g[0].incarnation, g[0].status),
                (2, 3, Status::Dead)
            );
            assert_eq!((g[1].id, g[1].status), (1, Status::Alive));
        }
        // Forgotten after `lost_rounds`: no more attempts.
        let config = Config {
            lost_rounds: 15,
            ..Config::default()
        };
        let mut m = Membership::new(1, "test://1", Meta::new(), config, test_draws(1, 1));
        m.join([]);
        m.receive(3, gossip(0, vec![alive(2, 0), alive(3, 0), alive(4, 0)]));
        m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
        assert!(!pings_to(&mut m, 2, 15).is_empty());
        assert_eq!(m.lost().count(), 0);
        assert!(pings_to(&mut m, 2, 40).is_empty());
    }

    #[test]
    fn a_lost_member_is_no_longer_tried_once_back_or_gone() {
        let mut m = with_members([2, 3, 4]);
        m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
        m.receive(3, gossip(0, vec![with(alive(4, 0), Status::Dead)]));
        assert_eq!(m.lost().collect::<Vec<_>>(), [2, 4]);
        // 2 refutes; 4 leaves for good.
        m.receive(3, gossip(1, vec![alive(2, 1)]));
        m.receive(3, gossip(2, vec![with(alive(4, 1), Status::Left)]));
        assert_eq!(m.lost().count(), 0);
        assert!(pings_to(&mut m, 4, 30).is_empty());
        // A member that left was never lost.
        m.receive(3, gossip(3, vec![with(alive(2, 2), Status::Left)]));
        assert_eq!(m.lost().count(), 0);
    }

    #[test]
    fn about_k_members_of_a_view_try_each_lost_member() {
        let k = Config::default().observers;
        for n in [3usize, 5, 50, 1000] {
            for lost in [7u64, 1234, u64::MAX / 3] {
                let trying = (0..n as u64).filter(|&me| tries(me, lost, k, n)).count();
                if n <= k {
                    assert_eq!(trying, n);
                } else {
                    assert!((1..=4 * k).contains(&trying), "{n}, {lost}: {trying}");
                }
            }
        }
    }

    #[test]
    fn a_ping_from_a_member_held_dead_is_answered_with_its_verdict() {
        let mut m = with_members([2, 3]);
        m.receive(3, gossip(0, vec![with(alive(2, 4), Status::Dead)]));
        let ping = Message::Ping {
            heartbeat: 9,
            seq: 1,
            target: 1,
            digest: 0,
            gossip: vec![alive(2, 4)],
        };
        let out = m.receive(2, ping);
        let Some(Message::Ack { gossip, .. }) = out
            .messages
            .iter()
            .find(|o| o.to == Some(2))
            .map(|o| o.message.clone())
        else {
            panic!("no ack: {out:?}");
        };
        assert_eq!(
            (gossip[0].id, gossip[0].incarnation, gossip[0].status),
            (2, 4, Status::Dead)
        );
        // The sender's own alive record of the same incarnation does not
        // outrank the verdict.
        assert_eq!(m.status(2), Some(Status::Dead));
    }

    #[test]
    fn a_ping_that_says_i_am_dead_is_refuted_in_the_ack() {
        let mut m = with_members([2, 3]);
        let ping = Message::Ping {
            heartbeat: 1,
            seq: 1,
            target: 1,
            digest: 0,
            gossip: vec![with(alive(1, 0), Status::Dead), alive(2, 0)],
        };
        let out = m.receive(2, ping);
        assert_eq!(out.events, vec![Event::Refuted { incarnation: 1 }]);
        let ack = out.messages.iter().find(|o| o.to == Some(2)).unwrap();
        let Message::Ack { gossip, .. } = &ack.message else {
            panic!("{ack:?}");
        };
        assert_eq!((gossip[0].id, gossip[0].incarnation), (1, 1));
        assert_eq!(gossip[0].status, Status::Alive);
    }

    #[test]
    fn an_ack_that_brings_its_sender_back_starts_a_full_list_exchange() {
        let mut m = with_members([2, 3]);
        m.receive(3, gossip(0, vec![with(alive(2, 0), Status::Dead)]));
        let ack = Message::Ack {
            heartbeat: 5,
            seq: 99,
            digest: 0,
            gossip: vec![alive(2, 1)],
        };
        let out = m.receive(2, ack);
        assert_eq!(out.events, vec![Event::Joined(2)]);
        assert!(
            out.messages
                .iter()
                .any(|o| o.to == Some(2) && matches!(o.message, Message::Sync { reply: true, .. })),
            "{out:?}"
        );
        // An ack from a member that stayed in the view starts none.
        let ack = Message::Ack {
            heartbeat: 6,
            seq: 100,
            digest: 0,
            gossip: vec![],
        };
        let out = m.receive(3, ack);
        assert!(
            !out.messages
                .iter()
                .any(|o| matches!(o.message, Message::Sync { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn a_full_list_suspects_a_member_held_alive_that_it_declares_dead() {
        let mut m = with_members([2, 3, 4]);
        let list = Message::Sync {
            heartbeat: 1,
            members: vec![with(alive(2, 0), Status::Dead), alive(3, 0)],
            reply: false,
        };
        let out = m.receive(3, list);
        assert_eq!(out.events, vec![Event::Suspected(2)]);
        assert_eq!(m.status(2), Some(Status::Suspect));
        // A list's verdict applies at once to a member held suspected, and
        // gossip's verdicts always do.
        let list = Message::Sync {
            heartbeat: 2,
            members: vec![with(alive(2, 0), Status::Dead)],
            reply: false,
        };
        assert_eq!(m.receive(3, list).events, vec![Event::Died(2)]);
        let out = m.receive(3, gossip(3, vec![with(alive(4, 0), Status::Dead)]));
        assert_eq!(out.events, vec![Event::Died(4)]);
    }

    fn in_cluster(id: WorkerId, cluster: &str) -> Update {
        Update {
            meta: [(CLUSTER_KEY.to_string(), cluster.to_string())].into(),
            ..alive(id, 0)
        }
    }

    /// Member 1 in cluster "a", with members 2 to 7 in clusters a, a, b, b, c, c.
    fn three_clusters() -> Membership {
        let mut m = Membership::new(
            1,
            "test://1",
            [(CLUSTER_KEY.to_string(), "a".to_string())].into(),
            Config::default(),
            test_draws(1, 7),
        );
        m.join([]);
        let all = (2..=7)
            .map(|id| in_cluster(id, ["a", "b", "c"][(id as usize - 2) / 2]))
            .collect();
        m.receive(2, gossip(0, all));
        m
    }

    #[test]
    fn probes_stay_mostly_inside_the_cluster() {
        let mut m = three_clusters();
        let mut local = 0;
        let mut remote = 0;
        drive(&mut m, 2_000, |round, o| match o.message {
            Message::Ping { seq, target, .. } => {
                if target <= 3 {
                    local += 1;
                } else {
                    remote += 1;
                }
                vec![(target, ack(round, seq))]
            }
            _ => vec![],
        });
        let share = remote as f64 / (local + remote) as f64;
        assert!(
            (0.24..=0.26).contains(&share),
            "{local} local, {remote} remote"
        );
    }

    #[test]
    fn helpers_come_from_the_target_cluster_and_from_mine() {
        let mut m = three_clusters();
        let mut groups: BTreeMap<u64, (WorkerId, Vec<WorkerId>)> = BTreeMap::new();
        drive(&mut m, 30, |round, o| match &o.message {
            // Member 4, in cluster b, never answers.
            Message::Ping { target: 4, .. } => vec![],
            Message::Ping { seq, target, .. } => vec![(*target, ack(round, *seq))],
            Message::PingReq { target, seq, .. } => {
                let helper = o.to.expect("helper");
                groups
                    .entry(*seq)
                    .or_insert((*target, vec![]))
                    .1
                    .push(helper);
                vec![(helper, nack(round, *seq))]
            }
            _ => vec![],
        });
        let (target, helpers) = groups.values().next().expect("an indirect probe");
        assert_eq!(*target, 4);
        assert_eq!(helpers.len(), 3);
        // Cluster b has one other member, 5; the controls come from this
        // member's cluster a (2 and 3).
        assert!(helpers.contains(&5), "{helpers:?}");
        assert!(helpers.contains(&2) && helpers.contains(&3), "{helpers:?}");
    }

    #[test]
    fn rounds_are_learned_per_cluster() {
        let mut m = three_clusters();
        // Acks from cluster a come within the round; from clusters b and c two
        // rounds later.
        let mut pending: Vec<(u64, WorkerId, u64)> = Vec::new();
        for _ in 0..400 {
            let out = m.tick();
            let round = m.round();
            for (_, from, seq) in pending.extract_if(.., |(due, _, _)| *due <= round) {
                m.receive(from, ack(round, seq));
            }
            for o in out.messages {
                match o.message {
                    Message::Ping { seq, target, .. } if target <= 3 => {
                        m.receive(target, ack(round, seq));
                    }
                    Message::Ping { seq, target, .. } => pending.push((round + 2, target, seq)),
                    // The helpers relay the ack in time.
                    Message::PingReq { seq, .. } => {
                        m.receive(o.to.expect("helper"), ack(round, seq));
                    }
                    _ => {}
                }
            }
        }
        let health = m.local_health();
        assert_eq!(m.probe_rounds_for(Some("a")), 1 + health);
        let far = m.probe_rounds_for(Some("b")) - health;
        assert!(far >= 2 && far <= m.config().max_probe_rounds, "{far}");
        assert_eq!(m.probe_rounds_for(Some("elsewhere")), 1 + health);
    }

    #[test]
    fn bounds_grow_with_log_n() {
        let c = Config::default();
        assert_eq!(c.suspicion_rounds(5), 4);
        assert_eq!(c.suspicion_rounds(1000), 12);
        assert_eq!(c.suspicion_rounds_after(1000, 0), 72);
        assert_eq!(c.retransmit_limit(50), 8);
        assert_eq!(c.retransmit_limit(1000), 16);
        assert_eq!(c.sync_rounds_for(10), 30);
        assert_eq!(c.sync_rounds_for(1000), 150);
        assert_eq!(c.witnesses_in(2), 0);
        assert_eq!(c.witnesses_in(1000), 3);
        assert_eq!(c.confirmations_in(2), 1);
    }
}

#[cfg(test)]
mod rumor_tests {
    use super::*;

    fn u(id: WorkerId) -> Update {
        Update {
            id,
            incarnation: 0,
            status: Status::Alive,
            addr: String::new(),
            meta: Meta::new(),
            accuser: None,
        }
    }

    #[test]
    fn a_new_rumor_goes_first() {
        let mut r = Rumors::default();
        for id in 0..100 {
            r.push(u(id), Class::News);
        }
        let mut out = Vec::new();
        for _ in 0..10 {
            r.take(16, 16, 999, &mut out);
        }
        r.push(u(500), Class::News);
        out.clear();
        r.take(16, 16, 999, &mut out);
        assert_eq!(
            out[0].id,
            500,
            "{:?}",
            out.iter().map(|u| u.id).collect::<Vec<_>>()
        );
    }
}
