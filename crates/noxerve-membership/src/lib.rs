//! Leaderless membership: who is in the deployment, without a coordinator.
//!
//! Every worker runs one [`Membership`]. Together they keep a member list in
//! the style of SWIM (Das, Gupta and Motivala, 2002), with refinements from
//! Lifeguard (Dadgar, Phillips and Currey, 2018) and HashiCorp's memberlist.
//! No member has a special role.
//!
//! - **Probing.** Once per protocol period each member pings one other
//!   member, taken from a shuffled round-robin list. If no ack arrives within
//!   the probe timeout, it asks `k` other members to ping the target for it
//!   (`PingReq`). If no ack, direct or forwarded, arrives by the end of the
//!   period, the prober **suspects** the target.
//! - **Suspicion.** A live member that hears it is suspected **refutes** the
//!   suspicion by raising its incarnation number; probes sent to a suspect
//!   carry the suspicion, so it hears quickly. A suspicion times out after
//!   `suspicion_mult × max(1, log10 n)` periods once `k` other members
//!   confirmed it, and up to `suspicion_max_mult` times later while nobody
//!   does. Then a member declares the suspect **dead** only if the
//!   suspicion was confirmed, or if two probes of its own, sent out of turn,
//!   fail as well.
//! - **Dissemination.** Every change is a rumor that rides, piggybacked, on
//!   pings and acks. Each member sends a rumor at most
//!   `retransmit_mult × ceil(log10(n + 1))` times. Refutations go first,
//!   then other failure news, then the rest, least-sent first within each
//!   class, so the gossip per message stays bounded however large the
//!   cluster, a burst of joins cannot delay a suspicion, and a burst of
//!   failures cannot delay a refutation.
//! - **Repair.** Pings and acks carry a digest of the sender's member set.
//!   A member whose probes keep meeting different digests for
//!   `repair_after` exchanges full lists with a peer; this is how a burst
//!   of joins converges. Every sync interval, each member also exchanges
//!   lists with one random member, which repairs anything gossip lost.
//! - **Join and leave.** A newcomer joins through *any* member it can reach:
//!   that member adds it, starts the rumor, and sends back its full list. A
//!   member that leaves tells a few members, and the news spreads like any
//!   rumor.
//! - **Local health.** As in Lifeguard, a member keeps a score of its own
//!   health: failed probes whose helpers sent no nack, suspicions about
//!   itself, and its own missed deadlines raise it; answered probes lower
//!   it. The score multiplies its probe interval and probe timeouts, so a
//!   member that is slow itself stops accusing healthy ones. A probe with
//!   missing nacks waits once more before it accuses, and after a missed
//!   deadline the member holds its verdicts until the messages that queued
//!   up meanwhile are handled.
//! - **Sites.** A member's metadata can name its node's site
//!   ([`SITE_KEY`]). Members probe mostly inside their own site and send a
//!   fixed share of probes to other sites, ask helpers from the target's
//!   site, confirm suspicions in other sites with a few probes out of
//!   turn, and learn a probe timeout per site from measured round trips.
//!
//! The state machine is **sans-IO**. It opens no sockets, spawns no tasks
//! and never reads a clock. The caller drives it with [`Membership::tick`]
//! and [`Membership::receive`], passing the current time, and sends the
//! [`Outgoing`] messages they return over its links. Time is a [`Duration`]
//! since any fixed origin the caller picks, such as the start of the
//! process. Randomness comes from a seed given at construction, so a run is
//! fully determined by its inputs; [`sim`] uses that to test whole clusters
//! in one thread.
//!
//! [`Membership::view`] turns the member list into the
//! [`noxerve_placement::View`] that placement takes as input.
//!
//! The wire format of [`Message`] is provisional; see [`encode`].

#![forbid(unsafe_code)]

mod rng;
pub mod sim;
mod wire;

pub use rng::Rng;
pub use wire::{DecodeError, Message, Meta, SITE_KEY, Status, Update, decode, encode};

use noxerve_placement::{Profile, View, WorkerId};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

/// Tuning. The defaults suit a local network or a data centre and follow
/// memberlist's LAN profile; local health awareness and site awareness make
/// them hold on slow members and between distant sites too.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// One protocol period: the time between two probes started by the same
    /// member, before the local health multiplier. Default 1 s.
    pub probe_interval: Duration,
    /// How long to wait for a direct ack before asking other members to
    /// probe, for a site with no measured round trips (or with
    /// `learn_timeouts` off). Must be shorter than `probe_interval`.
    /// Default 500 ms.
    pub probe_timeout: Duration,
    /// How many members are asked to probe indirectly (SWIM's `k`). Also the
    /// number of members a leaving member tells directly. Default 3.
    pub indirect_checks: usize,
    /// The shortest suspicion timeout, in periods, is
    /// `suspicion_mult × max(1, log10 n)`. Default 4: 8 s with 100 members,
    /// 12 s with 1000.
    pub suspicion_mult: u32,
    /// A suspicion nobody confirms times out after `suspicion_max_mult`
    /// times the shortest timeout. Default 6.
    pub suspicion_max_mult: u32,
    /// How many independent confirmations (suspicions of the same
    /// incarnation by other accusers) bring the timeout down to the
    /// shortest. In between it falls logarithmically, as in Lifeguard
    /// (Dadgar, Phillips and Currey, 2018). A crashed member is soon
    /// suspected by many, so it is declared dead quickly; a member that one
    /// accuser suspects through a bad link has time to refute. Default 3.
    pub suspicion_confirmations: usize,
    /// Each member sends a rumor at most
    /// `retransmit_mult × ceil(log10(n + 1))` times (SWIM's `λ log n`).
    /// Default 4: 12 times with 100 members, 16 with 1000.
    pub retransmit_mult: u32,
    /// The most updates piggybacked on one message. Default 16.
    pub max_piggyback: usize,
    /// Base interval of the full-list exchange with a random member. Above
    /// 32 members it is multiplied by `ceil(log2(n / 32))`, so the cost per
    /// member stays modest as lists grow. Default 30 s.
    pub sync_interval: Duration,
    /// When every probe exchange for this long showed a peer with a
    /// different member list (by digest), exchange full lists with that
    /// peer. A single change spreads by gossip well within it; a burst of
    /// joins does not. At most one such exchange per member per
    /// `repair_after`. Default 5 s.
    pub repair_after: Duration,
    /// How long a newcomer waits for an answer before it tries the next
    /// address. Default 1 s.
    pub join_timeout: Duration,
    /// How long records of dead and left members are kept, so that stale
    /// gossip cannot bring them back. Default 120 s.
    pub tombstone_ttl: Duration,
    /// Local health awareness (Lifeguard's LHA): the highest local health
    /// multiplier. The score runs from 0 to `awareness_max - 1`; the probe
    /// interval and probe timeouts are multiplied by `score + 1`. A failed
    /// probe of a member in this member's own site raises the score by the
    /// number of helpers that sent no nack (by 1 if no helper was asked), a
    /// refuted suspicion about this member raises it by 1, a missed
    /// deadline by 1, and every answered probe lowers it by 1. A probe with
    /// missing nacks from this member's own site waits one more period
    /// before it accuses. 1 turns local health awareness off. Default 8, as
    /// in memberlist.
    pub awareness_max: u32,
    /// A [`Membership::tick`] this much later than
    /// [`Membership::next_deadline`] is a missed deadline: the member was
    /// not running (a pause, an overloaded machine). It raises the local
    /// health score, and verdicts (indirect probes, suspicions, deaths)
    /// wait for as long as the tick was late, up to one probe interval, so
    /// that messages that arrived meanwhile are handled first. At most one
    /// such hold per probe interval. Only with local health awareness on.
    /// Default 100 ms.
    pub tick_tolerance: Duration,
    /// Site-aware probing, for members whose metadata names a site
    /// ([`SITE_KEY`]): most probes go to members of the same site, a share
    /// `cross_site_share` to members of other sites, and indirect probes
    /// ask helpers from the target's site first. Default on.
    pub site_aware: bool,
    /// The share of probes sent to members of other sites, from 0 to 1.
    /// Probes alternate deterministically, so with 0.25 every fourth probe
    /// crosses sites. Each member is still probed about once per period on
    /// average; a member whose whole site fails is probed from outside
    /// about `cross_site_share` times per period. 0 means sites never
    /// probe each other, which leaves failures of a whole site undetected.
    /// Default 0.25.
    pub cross_site_share: f64,
    /// Learn a probe timeout per site from the round trips of answered
    /// direct probes: a smoothed round trip and its mean deviation, as TCP
    /// does (RFC 6298), timeout `srtt + 4 × rttvar`, clamped to
    /// `probe_timeout_min..=probe_timeout_max`. Members without a site share
    /// one estimate. Default on.
    pub learn_timeouts: bool,
    /// The shortest learned probe timeout. Default 200 ms.
    pub probe_timeout_min: Duration,
    /// The longest learned probe timeout. A probe whose timeout is above
    /// half the probe interval waits twice its timeout before it fails.
    /// Default 1 s.
    pub probe_timeout_max: Duration,
    /// Fixed probe timeouts for some sites, used instead of learned ones.
    /// Default none.
    pub site_timeouts: BTreeMap<String, Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            probe_interval: Duration::from_secs(1),
            probe_timeout: Duration::from_millis(500),
            indirect_checks: 3,
            suspicion_mult: 4,
            suspicion_max_mult: 6,
            suspicion_confirmations: 3,
            retransmit_mult: 4,
            max_piggyback: 16,
            sync_interval: Duration::from_secs(30),
            repair_after: Duration::from_secs(5),
            join_timeout: Duration::from_secs(1),
            tombstone_ttl: Duration::from_secs(120),
            awareness_max: 8,
            tick_tolerance: Duration::from_millis(100),
            site_aware: true,
            cross_site_share: 0.25,
            learn_timeouts: true,
            probe_timeout_min: Duration::from_millis(200),
            probe_timeout_max: Duration::from_secs(1),
            site_timeouts: BTreeMap::new(),
        }
    }
}

impl Config {
    /// The defaults with local health awareness, site awareness and learned
    /// timeouts all off: plain SWIM with Lifeguard's suspicion timeouts.
    /// For comparisons.
    pub fn uniform() -> Self {
        Self {
            awareness_max: 1,
            site_aware: false,
            learn_timeouts: false,
            ..Self::default()
        }
    }

    /// The shortest suspicion timeout in a view of `n` members: the timeout
    /// of a fully confirmed suspicion.
    pub fn suspicion_timeout(&self, n: usize) -> Duration {
        let periods = self.suspicion_mult as f64 * (n.max(1) as f64).log10().max(1.0);
        self.probe_interval.mul_f64(periods)
    }

    /// The suspicion timeout after `confirmations` independent
    /// confirmations, in a view of `n` members.
    pub fn suspicion_timeout_after(&self, n: usize, confirmations: usize) -> Duration {
        let min = self.suspicion_timeout(n);
        let max = min * self.suspicion_max_mult.max(1);
        // A small view cannot produce many confirmations: everyone but the
        // suspect and the first accuser.
        let k = self.suspicion_confirmations.min(n.saturating_sub(2));
        if k == 0 || confirmations >= k {
            return min;
        }
        let fraction = ((confirmations + 1) as f64).ln() / ((k + 1) as f64).ln();
        max.saturating_sub((max - min).mul_f64(fraction)).max(min)
    }

    /// How often each member sends one rumor, in a view of `n` members.
    pub fn retransmit_limit(&self, n: usize) -> u32 {
        let log = ((n + 1) as f64).log10().ceil() as u32;
        (self.retransmit_mult * log).max(1)
    }

    /// The full-list exchange interval in a view of `n` members.
    pub fn sync_interval_for(&self, n: usize) -> Duration {
        let scale = if n <= 32 {
            1
        } else {
            ((n as f64 / 32.0).log2().ceil() as u32).max(1)
        };
        self.sync_interval * scale
    }

    /// Whether local health awareness is on.
    fn awareness(&self) -> bool {
        self.awareness_max > 1
    }
}

/// The metadata a worker announces for its node: the site of the node
/// profile, under [`SITE_KEY`]. Callers may add keys of their own.
pub fn node_meta(profile: &Profile) -> Meta {
    let mut meta = Meta::new();
    if let Some(site) = &profile.site {
        meta.insert(SITE_KEY.to_string(), site.clone());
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
}

/// A running suspicion: when this member heard of it, and who accused.
#[derive(Clone, Debug)]
struct Suspicion {
    since: Duration,
    accusers: BTreeSet<WorkerId>,
    deadline: Duration,
    /// The timeout passed and this member is probing the suspect itself
    /// before it gives a verdict.
    checking: bool,
    /// How many of those probes failed.
    failed_checks: u32,
}

/// How many of its own probes in a row must fail before a member declares
/// an unconfirmed suspect dead. One lost-message streak is not enough.
const CHECKS: u32 = 2;

#[derive(Clone, Copy, Debug)]
struct Probe {
    target: WorkerId,
    seq: u64,
    sent: Duration,
    /// How long to wait for the direct ack.
    timeout: Duration,
    /// How long the whole probe, indirect part included, may take.
    window: Duration,
    indirect: bool,
    /// Helpers asked to probe indirectly whose nacks count (those of this
    /// member's own site), and nacks received from them.
    expected: u32,
    nacks: u32,
    /// The window was extended once because nacks were missing.
    extended: bool,
    /// No missed deadline happened during the probe.
    clean: bool,
}

#[derive(Clone, Copy, Debug)]
struct Forward {
    requester: WorkerId,
    seq: u64,
    expires: Duration,
    /// When to send a nack if the target has not answered; `None` when no
    /// nack was asked for or it was sent.
    nack_at: Option<Duration>,
}

/// A shuffled round-robin list of probe targets (SWIM's time-bounded
/// completeness: each member in it is probed once per round).
#[derive(Default)]
struct Ring {
    order: Vec<WorkerId>,
    pos: usize,
}

/// A smoothed round trip to one site and its mean deviation, in seconds
/// (RFC 6298).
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

    fn timeout(&self) -> Duration {
        Duration::from_secs_f64(self.srtt + 4.0 * self.rttvar)
    }
}

#[derive(Clone, Debug)]
struct Joining {
    seeds: Vec<String>,
    next: usize,
    retry_at: Duration,
}

/// Rumors waiting to be piggybacked: one per member. Refutations go first,
/// then failure news (suspicions, deaths, departures), then join and
/// metadata news. Suspicion timeouts race against failure news, and a
/// refutation is the only news that stops a false death: when many members
/// fail at once, fresh suspicions and confirmations keep coming, and must
/// not crowd it out. Within each class, least-sent rumors go first, and
/// the newest among equals.
#[derive(Default)]
struct Rumors {
    by_id: BTreeMap<WorkerId, Rumor>,
    queue: BTreeSet<RumorKey>,
    next: u64,
}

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
    rng: Rng,
    seq: u64,
    probe: Option<Probe>,
    next_probe: Duration,
    /// Probe targets in this member's site (every member, without site
    /// awareness), and in other sites.
    local: Ring,
    remote: Ring,
    /// Accumulates `cross_site_share` per probe; a probe crosses sites when
    /// it reaches 1.
    cross_credit: f64,
    /// The local health score (Lifeguard's LHM minus one).
    health: u32,
    /// Verdicts wait until then, after a missed deadline.
    hold_until: Duration,
    /// The time of the latest call, and the deadline it announced (never
    /// before that time): a tick later than it was late.
    last_now: Duration,
    announced: Option<Duration>,
    last_hold: Option<Duration>,
    /// Round-trip estimates by site ("" for members without one).
    rtt: BTreeMap<String, Rtt>,
    suspects: BTreeMap<WorkerId, Suspicion>,
    urgent: VecDeque<WorkerId>,
    /// Suspects in other sites to probe out of turn, to confirm or not.
    confirm: VecDeque<WorkerId>,
    forwards: BTreeMap<u64, Forward>,
    rumors: Rumors,
    graves: VecDeque<(Duration, WorkerId, u64)>,
    join: Option<Joining>,
    next_sync: Duration,
    next_repair: Duration,
    mismatch_since: Option<Duration>,
    quiet: bool,
    digest: u64,
    out: Output,
}

impl Membership {
    /// Creates the state machine of worker `id`, reachable at `addr`.
    ///
    /// `seed` drives every random choice; give each worker a different one,
    /// for example from the operating system's random source. The member
    /// starts alone, with incarnation 0: call [`join`](Self::join) next.
    ///
    /// # Panics
    ///
    /// If `config.probe_timeout` is not shorter than
    /// `config.probe_interval`, or if `config.probe_timeout_min` is above
    /// `config.probe_timeout_max`.
    pub fn new(
        id: WorkerId,
        addr: impl Into<String>,
        meta: Meta,
        config: Config,
        seed: u64,
    ) -> Self {
        assert!(
            config.probe_timeout < config.probe_interval,
            "probe_timeout must be shorter than probe_interval"
        );
        assert!(
            config.probe_timeout_min <= config.probe_timeout_max,
            "probe_timeout_min must not be above probe_timeout_max"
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
            rng: Rng::new(seed ^ id.rotate_left(17)),
            seq: 0,
            probe: None,
            next_probe: Duration::ZERO,
            local: Ring::default(),
            remote: Ring::default(),
            cross_credit: 0.0,
            health: 0,
            hold_until: Duration::ZERO,
            last_now: Duration::ZERO,
            announced: None,
            last_hold: None,
            rtt: BTreeMap::new(),
            suspects: BTreeMap::new(),
            urgent: VecDeque::new(),
            confirm: VecDeque::new(),
            forwards: BTreeMap::new(),
            rumors: Rumors::default(),
            graves: VecDeque::new(),
            join: None,
            next_sync: Duration::ZERO,
            next_repair: Duration::ZERO,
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

    /// This member's site, from its metadata ([`SITE_KEY`]).
    pub fn site(&self) -> Option<&str> {
        self.meta.get(SITE_KEY).map(String::as_str)
    }

    /// The local health score, from 0 (healthy) to
    /// `config.awareness_max - 1`. Probe intervals and timeouts are
    /// multiplied by one more than it.
    pub fn local_health(&self) -> u32 {
        self.health
    }

    /// The direct-probe timeout for a member of `site` (`None`: a member
    /// without one), with the local health multiplier applied.
    pub fn probe_timeout_for(&self, site: Option<&str>) -> Duration {
        self.base_timeout(site.unwrap_or("")) * self.multiplier()
    }

    /// How many rumors wait to be piggybacked. For diagnostics.
    pub fn pending_rumors(&self) -> usize {
        self.rumors.len()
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

    /// When [`tick`](Self::tick) must be called next at the latest. `None`
    /// before the first call, and after leaving.
    pub fn next_deadline(&self) -> Option<Duration> {
        if !self.started || self.left {
            return None;
        }
        let mut next = self.next_sync;
        // Verdicts wait for the end of a hold.
        let verdict = |t: Duration| t.max(self.hold_until);
        if let Some(p) = &self.probe {
            let phase = if p.indirect { p.window } else { p.timeout };
            next = next.min(verdict(p.sent + phase));
        } else {
            next = next.min(self.next_probe);
        }
        if let Some(j) = &self.join {
            next = next.min(j.retry_at);
        }
        if let Some(t) = self.suspects.values().map(|s| s.deadline).min() {
            next = next.min(verdict(t));
        }
        if let Some(t) = self.forwards.values().filter_map(|f| f.nack_at).min() {
            next = next.min(t);
        }
        if let Some(&(t, _, _)) = self.graves.front() {
            next = next.min(t + self.config.tombstone_ttl);
        }
        Some(next)
    }

    /// Joins a cluster through any of `seeds`, the link addresses of members
    /// (any members: none has a special role). They are tried one at a time,
    /// starting with a random one, every `join_timeout`, until one answers.
    /// With no seeds, this member starts a new cluster on its own.
    pub fn join(&mut self, now: Duration, seeds: impl IntoIterator<Item = String>) -> Output {
        self.init(now);
        let seeds: Vec<String> = seeds.into_iter().filter(|s| *s != self.addr).collect();
        // Announce this member through its own gossip too, not only through
        // the member that lets it in.
        self.rumors.push(self.self_update(), Class::News);
        if seeds.is_empty() {
            self.joined = true;
            self.join = None;
        } else {
            let next = self.rng.index(seeds.len());
            self.join = Some(Joining {
                seeds,
                next,
                retry_at: now,
            });
            self.retry_join(now);
        }
        self.take_output()
    }

    /// Leaves the cluster: tells `indirect_checks` members directly and
    /// lets the announcement spread with gossip. The member stops probing,
    /// but keeps answering probes (which carry the announcement) until the
    /// caller stops driving it.
    pub fn leave(&mut self, now: Duration) -> Output {
        self.init(now);
        if self.left {
            return self.take_output();
        }
        self.left = true;
        self.incarnation += 1;
        self.view_changed(self.id);
        self.probe = None;
        self.join = None;
        self.suspects.clear();
        self.urgent.clear();
        self.confirm.clear();
        let me = self.self_update();
        self.rumors.push(me.clone(), Class::Failure);
        for helper in self.pick_alive(self.config.indirect_checks.max(1), None) {
            self.send(
                helper,
                Message::Gossip {
                    gossip: vec![me.clone()],
                },
            );
        }
        self.take_output()
    }

    /// Announces new metadata, with a new incarnation.
    pub fn set_meta(&mut self, now: Duration, meta: Meta) -> Output {
        self.init(now);
        if !self.left && meta != self.meta {
            self.meta = meta;
            self.incarnation += 1;
            self.rumors.push(self.self_update(), Class::News);
        }
        self.take_output()
    }

    /// Advances timers: starts probes, escalates to indirect probes, turns
    /// failed probes into suspicions and expired suspicions into deaths,
    /// retries a join and starts the periodic full-list exchange. Call it at
    /// [`next_deadline`](Self::next_deadline), or more often.
    pub fn tick(&mut self, now: Duration) -> Output {
        let due = self.announced;
        self.init(now);
        if let Some(due) = due
            && self.config.awareness()
            && !self.left
            && now > due + self.config.tick_tolerance
        {
            self.missed_deadline(now, now - due);
        }
        if let Some(j) = &self.join
            && now >= j.retry_at
        {
            self.retry_join(now);
        }
        self.send_nacks(now);
        if !self.left {
            if now >= self.hold_until {
                let expired: Vec<WorkerId> = self
                    .suspects
                    .iter()
                    .filter(|(_, s)| s.deadline <= now)
                    .map(|(&id, _)| id)
                    .collect();
                for id in expired {
                    self.suspicion_expired(now, id);
                }
            }
            self.run_probe(now);
            if now >= self.next_sync {
                self.next_sync = now + self.config.sync_interval_for(self.len());
                if let Some(peer) = self.pick_alive(1, None).pop() {
                    let members = self.full_state();
                    self.send(
                        peer,
                        Message::Sync {
                            members,
                            reply: true,
                        },
                    );
                }
            }
        }
        self.forwards.retain(|_, f| f.expires > now);
        self.collect_graves(now);
        self.take_output()
    }

    /// Handles a message from worker `from`. `from` is the peer ID the link
    /// authenticated, not a claim inside the message.
    pub fn receive(&mut self, now: Duration, from: WorkerId, message: Message) -> Output {
        self.init(now);
        if from == self.id {
            return self.take_output();
        }
        match message {
            Message::Ping {
                seq,
                target,
                digest,
                gossip,
            } => {
                if target == self.id {
                    // A prober that believes something old about this
                    // member (typically a suspicion it already refuted)
                    // gets the current record straight back.
                    let outdated = gossip.iter().any(|u| {
                        u.id == self.id
                            && (u.incarnation < self.incarnation || u.status != Status::Alive)
                    });
                    self.apply_all(now, gossip);
                    let mut reply = self.gossip(Some(from));
                    if outdated && !self.left && !reply.iter().any(|u| u.id == self.id) {
                        reply.insert(0, self.self_update());
                    }
                    let own = self.digest;
                    self.send(
                        from,
                        Message::Ack {
                            seq,
                            digest: own,
                            gossip: reply,
                        },
                    );
                    self.compare_digest(now, from, digest);
                }
            }
            Message::PingReq {
                seq,
                target,
                target_addr,
                nack_after_ms,
                gossip,
            } => {
                self.apply_all(now, gossip);
                if target != self.id {
                    let own = self.next_seq();
                    let timeout = self.timeout_of(target);
                    let nack_at = nack_after_ms.map(|ms| now + Duration::from_millis(ms.into()));
                    // Relay a late ack as long as this member would wait for
                    // its own, and at least until the nack the requester
                    // asked for, which may be later if it is unhealthy.
                    let expires = (now + self.window(timeout)).max(nack_at.unwrap_or_default());
                    self.forwards.insert(
                        own,
                        Forward {
                            requester: from,
                            seq,
                            expires: expires + Duration::from_millis(1),
                            nack_at,
                        },
                    );
                    let gossip = self.gossip(Some(target));
                    self.out.messages.push(Outgoing {
                        to: Some(target),
                        addr: Some(target_addr),
                        message: Message::Ping {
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
            } => {
                self.apply_all(now, gossip);
                self.compare_digest(now, from, digest);
                if let Some(p) = self.probe.filter(|p| p.seq == seq) {
                    self.probe = None;
                    self.adjust_health(-1);
                    // A probe that was extended, or during which this
                    // member missed a deadline, measured this member's own
                    // delays as much as the link's.
                    if from == p.target && p.clean && !p.extended {
                        self.learn_rtt(p.target, now.saturating_sub(p.sent));
                    }
                    // The suspect answered this member's own check: it is
                    // alive, whatever the gossip says. Start the timeout
                    // over rather than give a verdict.
                    let timeout = self.config.suspicion_timeout_after(self.len(), 0);
                    if let Some(s) = self.suspects.get_mut(&p.target)
                        && s.checking
                    {
                        s.checking = false;
                        s.failed_checks = 0;
                        s.since = now;
                        s.deadline = now + timeout;
                    }
                } else if let Some(f) = self.forwards.remove(&seq) {
                    let gossip = self.gossip(Some(f.requester));
                    let digest = self.digest;
                    self.send(
                        f.requester,
                        Message::Ack {
                            seq: f.seq,
                            digest,
                            gossip,
                        },
                    );
                }
            }
            Message::Nack { seq } => {
                let vouches = self.vouches(from);
                if let Some(p) = &mut self.probe
                    && p.seq == seq
                    && from != p.target
                    && vouches
                {
                    p.nacks += 1;
                }
            }
            Message::Join { member } => {
                if !self.left && member.id == from && member.status == Status::Alive {
                    let addr = member.addr.clone();
                    self.apply(now, member);
                    let members = self.full_state();
                    self.out.messages.push(Outgoing {
                        to: Some(from),
                        addr: Some(addr),
                        message: Message::Sync {
                            members,
                            reply: false,
                        },
                    });
                }
            }
            Message::Sync { members, reply } => {
                // The list a newcomer receives repeats what everyone else
                // knows: it passes on only the failure news in it.
                self.quiet = !self.joined;
                self.apply_all(now, members);
                self.quiet = false;
                if !self.left {
                    self.joined = true;
                    self.join = None;
                    if reply {
                        let members = self.full_state();
                        self.send(
                            from,
                            Message::Sync {
                                members,
                                reply: false,
                            },
                        );
                    }
                }
            }
            Message::Gossip { gossip } => self.apply_all(now, gossip),
        }
        self.take_output()
    }

    /// Decodes `bytes` and handles the message, as [`receive`](Self::receive).
    pub fn receive_bytes(
        &mut self,
        now: Duration,
        from: WorkerId,
        bytes: &[u8],
    ) -> Result<Output, DecodeError> {
        let message = decode(bytes)?;
        Ok(self.receive(now, from, message))
    }

    fn init(&mut self, now: Duration) {
        self.last_now = self.last_now.max(now);
        if !self.started {
            self.started = true;
            // Random phases keep members from probing in lockstep.
            self.next_probe = now + self.config.probe_interval.mul_f64(self.rng.unit());
            self.next_sync = now + self.config.sync_interval.mul_f64(1.0 + self.rng.unit());
        }
    }

    fn take_output(&mut self) -> Output {
        // A deadline that is already past when announced is due now.
        self.announced = self.next_deadline().map(|d| d.max(self.last_now));
        std::mem::take(&mut self.out)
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

    fn retry_join(&mut self, now: Duration) {
        let member = self.self_update();
        let Some(j) = &mut self.join else { return };
        let addr = j.seeds[j.next].clone();
        j.next = (j.next + 1) % j.seeds.len();
        j.retry_at = now + self.config.join_timeout;
        self.out.messages.push(Outgoing {
            to: None,
            addr: Some(addr),
            message: Message::Join { member },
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

    fn run_probe(&mut self, now: Duration) {
        if let Some(p) = self.probe
            && now >= self.hold_until
        {
            if !p.indirect && now >= p.sent + p.timeout {
                let addr = self.members.get(&p.target).map(|r| r.addr.clone());
                let mut expected = 0;
                if let Some(target_addr) = addr {
                    // Helpers nack halfway through the indirect part of the
                    // probe, which leaves the other half for the request
                    // and the nack to travel. An early nack accuses nobody:
                    // it shows that this member hears its helpers.
                    let nack_after_ms = self
                        .config
                        .awareness()
                        .then(|| ((p.window - p.timeout) / 2).as_millis() as u32);
                    for helper in self.pick_helpers(self.config.indirect_checks, p.target) {
                        let gossip = self.gossip(Some(helper));
                        self.send(
                            helper,
                            Message::PingReq {
                                seq: p.seq,
                                target: p.target,
                                target_addr: target_addr.clone(),
                                nack_after_ms,
                                gossip,
                            },
                        );
                        expected += u32::from(self.vouches(helper));
                    }
                }
                self.probe = Some(Probe {
                    indirect: true,
                    expected,
                    ..p
                });
            }
            if now >= p.sent + p.window {
                let mut p = self.probe.take().expect("a probe is running");
                // Lifeguard: a helper whose nack arrived reached this
                // member, so the failure is not this member's; a missing
                // nack points at its own links or processing. Only probes
                // inside this member's site count for its health: there all
                // helpers vouch, so one lost message is not mistaken for
                // ill health. Elsewhere one helper vouches, and its missing
                // nack only makes the probe wait once more.
                let missing = p.expected.saturating_sub(p.nacks);
                let local = self
                    .members
                    .get(&p.target)
                    .is_none_or(|r| !self.is_remote(r));
                if self.config.awareness() && !p.extended && missing > 0 {
                    // The answers may be waiting in this member's own
                    // queue: wait once more, one period at the new health
                    // multiplier, before accusing anyone.
                    if local {
                        self.adjust_health(missing as i32);
                    }
                    p.extended = true;
                    p.window = now - p.sent + self.period();
                    self.probe = Some(p);
                } else {
                    if local && p.expected == 0 && !p.extended {
                        self.adjust_health(1);
                    }
                    self.suspect(now, p.target);
                }
            }
        }
        if self.probe.is_none() && now >= self.next_probe {
            let period = self.period();
            self.next_probe += period;
            if self.next_probe <= now {
                self.next_probe = now + period;
            }
            if let Some(target) = self
                .next_urgent()
                .or_else(|| self.next_confirm())
                .or_else(|| self.next_target())
            {
                let seq = self.next_seq();
                let gossip = self.gossip(Some(target));
                let digest = self.digest;
                self.send(
                    target,
                    Message::Ping {
                        seq,
                        target,
                        digest,
                        gossip,
                    },
                );
                let timeout = self.timeout_of(target);
                self.probe = Some(Probe {
                    target,
                    seq,
                    sent: now,
                    timeout,
                    window: self.window(timeout),
                    indirect: false,
                    expected: 0,
                    nacks: 0,
                    extended: false,
                    clean: true,
                });
            }
        }
    }

    /// A tick came `late` after its deadline: this member was not running.
    /// It counts against its local health, and verdicts wait as long as the
    /// tick was late (up to one probe interval), so that the messages that
    /// queued up meanwhile are handled before anything is concluded from
    /// missing answers. At most one hold starts per probe interval, so a
    /// member that is late all the time still gives verdicts; for it the
    /// health multiplier does the work.
    fn missed_deadline(&mut self, now: Duration, late: Duration) {
        self.adjust_health(1);
        if let Some(p) = &mut self.probe {
            p.clean = false;
        }
        let interval = self.config.probe_interval;
        if self.last_hold.is_none_or(|t| now >= t + interval) {
            self.last_hold = Some(now);
            self.hold_until = now + late.min(interval);
        }
    }

    /// Sends the nacks that are due: helpers whose ping got no ack in time.
    fn send_nacks(&mut self, now: Duration) {
        let due: Vec<(WorkerId, u64)> = self
            .forwards
            .values_mut()
            .filter(|f| f.nack_at.is_some_and(|t| t <= now))
            .map(|f| {
                f.nack_at = None;
                (f.requester, f.seq)
            })
            .collect();
        for (requester, seq) in due {
            self.send(requester, Message::Nack { seq });
        }
    }

    fn adjust_health(&mut self, delta: i32) {
        if self.config.awareness() {
            let max = self.config.awareness_max as i64 - 1;
            self.health = (self.health as i64 + delta as i64).clamp(0, max) as u32;
        }
    }

    /// The local health multiplier.
    fn multiplier(&self) -> u32 {
        self.health + 1
    }

    /// The protocol period, stretched by the local health multiplier.
    fn period(&self) -> Duration {
        self.config.probe_interval * self.multiplier()
    }

    /// How long a probe with direct timeout `timeout` may take in all: one
    /// period, or twice the timeout if that is longer, so that the indirect
    /// part has as long as the direct part.
    fn window(&self, timeout: Duration) -> Duration {
        self.period().max(timeout * 2)
    }

    /// The direct-probe timeout for a member of `site`, before the local
    /// health multiplier: configured, learned, or the default.
    fn base_timeout(&self, site: &str) -> Duration {
        if let Some(&t) = self.config.site_timeouts.get(site) {
            return t;
        }
        match self.rtt.get(site) {
            Some(r) if self.config.learn_timeouts => r
                .timeout()
                .clamp(self.config.probe_timeout_min, self.config.probe_timeout_max),
            _ => self.config.probe_timeout,
        }
    }

    /// The direct-probe timeout for member `id`.
    fn timeout_of(&self, id: WorkerId) -> Duration {
        self.base_timeout(self.site_of(id)) * self.multiplier()
    }

    /// Adds a round-trip sample for `id`'s site.
    fn learn_rtt(&mut self, id: WorkerId, rtt: Duration) {
        if !self.config.learn_timeouts {
            return;
        }
        let sample = rtt.as_secs_f64();
        let key = self.members.get(&id).map_or("", |r| site(&r.meta));
        match self.rtt.get_mut(key) {
            Some(r) => r.add(sample),
            None => {
                let key = key.to_string();
                self.rtt.insert(key, Rtt::new(sample));
            }
        }
    }

    /// The site of member `id`, "" if it has none or is unknown.
    fn site_of(&self, id: WorkerId) -> &str {
        self.members.get(&id).map_or("", |r| site(&r.meta))
    }

    /// Whether probing follows sites: site awareness is on and this member
    /// has a site.
    fn sited(&self) -> bool {
        self.config.site_aware && self.meta.contains_key(SITE_KEY)
    }

    /// Whether a member belongs to the remote ring: probing follows sites
    /// and the member is not in this member's site.
    fn is_remote(&self, r: &Record) -> bool {
        self.sited() && r.meta.get(SITE_KEY) != self.meta.get(SITE_KEY)
    }

    /// Whether a missing nack from `helper` counts against this member's
    /// health: always without site awareness, otherwise only from helpers
    /// in its own site. A helper in another site may be cut off together
    /// with the target, so its silence says nothing about this member.
    fn vouches(&self, helper: WorkerId) -> bool {
        !self.sited()
            || self
                .members
                .get(&helper)
                .is_some_and(|r| !self.is_remote(r))
    }

    /// Up to `count` alive members to probe `target` indirectly. With site
    /// awareness: from the target's site, which reaches it over short
    /// links, except one from this member's own site when the target is
    /// elsewhere, whose nack shows whether this member is the one cut off.
    /// Any other members fill up the rest.
    fn pick_helpers(&mut self, count: usize, target: WorkerId) -> Vec<WorkerId> {
        let target_site = self
            .members
            .get(&target)
            .and_then(|r| r.meta.get(SITE_KEY))
            .filter(|_| self.config.site_aware)
            .cloned();
        let Some(ts) = target_site else {
            return self.pick_alive(count, Some(target));
        };
        let alive = |id: WorkerId, r: &Record| id != target && r.status == Status::Alive;
        let mut picked = Vec::with_capacity(count);
        if let Some(mine) = self.meta.get(SITE_KEY).filter(|m| **m != ts && count >= 2) {
            picked = sample(&self.members, &mut self.rng, 1, |id, r| {
                alive(id, r) && r.meta.get(SITE_KEY) == Some(mine)
            });
        }
        let want = count - picked.len();
        picked.extend(sample(&self.members, &mut self.rng, want, |id, r| {
            alive(id, r) && r.meta.get(SITE_KEY) == Some(&ts)
        }));
        if picked.len() < count {
            let want = count - picked.len();
            let taken = picked.clone();
            picked.extend(sample(&self.members, &mut self.rng, want, |id, r| {
                alive(id, r) && r.meta.get(SITE_KEY) != Some(&ts) && !taken.contains(&id)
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
    /// exchange for `repair_after` showed a different member list, gossip
    /// is not catching up (typically after many workers joined at once):
    /// exchange full lists with the peer.
    fn compare_digest(&mut self, now: Duration, from: WorkerId, digest: u64) {
        if self.left || digest == self.digest {
            self.mismatch_since = None;
            return;
        }
        let since = *self.mismatch_since.get_or_insert(now);
        if now >= since + self.config.repair_after && now >= self.next_repair {
            self.mismatch_since = None;
            self.next_repair = now + self.config.repair_after;
            let members = self.full_state();
            self.send(
                from,
                Message::Sync {
                    members,
                    reply: true,
                },
            );
        }
    }

    /// A suspect in another site, to be probed out of turn: it is still
    /// suspected, and this member has not accused it itself.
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

    /// Members outside a site probe it only a share `cross_site_share` of
    /// the time, so suspicions there would be confirmed slowly. A member
    /// that hears of a new suspicion of a member in another site therefore
    /// probes it out of turn with probability `(k + 1) / r`, where `r` is
    /// the number of members outside the suspect's site: about `k + 1`
    /// extra probes in all, whatever the size of the cluster, and never a
    /// flood of pings at one member.
    fn maybe_confirm(&mut self, id: WorkerId) {
        let Some(r) = self.members.get(&id).filter(|r| self.is_remote(r)) else {
            return;
        };
        let suspect_site = r.meta.get(SITE_KEY);
        let outside = self
            .members
            .values()
            .filter(|m| m.status.in_view() && m.meta.get(SITE_KEY) != suspect_site)
            .count()
            + 1;
        let p = (self.config.suspicion_confirmations + 1) as f64 / outside as f64;
        if self.rng.chance(p.min(1.0)) {
            self.confirm.push_back(id);
        }
    }

    /// A suspect whose timeout passed, to be probed out of turn.
    fn next_urgent(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.urgent.pop_front() {
            if self.suspects.get(&id).is_some_and(|s| s.checking) {
                return Some(id);
            }
        }
        None
    }

    /// The next member to probe. Without site awareness, from one
    /// shuffled round-robin list of all members (SWIM's time-bounded
    /// completeness: each member is probed once per round). With it, from
    /// two such lists, one of this member's site and one of the others,
    /// alternating so that a share `cross_site_share` of probes crosses
    /// sites. When one list is empty, the other is used.
    fn next_target(&mut self) -> Option<WorkerId> {
        if !self.sited() {
            return self.next_in(false);
        }
        self.cross_credit += self.config.cross_site_share.clamp(0.0, 1.0);
        let remote = self.cross_credit >= 1.0;
        if remote {
            self.cross_credit -= 1.0;
        }
        self.next_in(remote).or_else(|| self.next_in(!remote))
    }

    /// The next target from the remote or the local ring, rebuilding it
    /// with a new shuffle when a round is over.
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
                self.rng.shuffle(&mut order);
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
    /// the current round of its ring.
    fn add_to_order(&mut self, id: WorkerId) {
        let remote = self.members.get(&id).is_some_and(|r| self.is_remote(r));
        let ring = if remote {
            &mut self.remote
        } else {
            &mut self.local
        };
        ring.order.push(id);
        let last = ring.order.len() - 1;
        let j = ring.pos + self.rng.index(ring.order.len() - ring.pos);
        ring.order.swap(j, last);
    }

    /// Up to `count` distinct random members that are alive (not suspected),
    /// never `except`.
    fn pick_alive(&mut self, count: usize, except: Option<WorkerId>) -> Vec<WorkerId> {
        sample(&self.members, &mut self.rng, count, |id, r| {
            r.status == Status::Alive && Some(id) != except
        })
    }

    /// Moves a known member to `status` at `incarnation`, keeping the view
    /// count, the epoch, the suspicion timers and the tombstones right.
    fn set_status(&mut self, now: Duration, id: WorkerId, incarnation: u64, status: Status) {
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
            self.graves.push_back((now, id, incarnation));
        }
    }

    /// A probe of `id` failed: this member accuses it, or confirms a
    /// running suspicion.
    fn suspect(&mut self, now: Duration, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if let Some(s) = self.suspects.get_mut(&id)
            && s.checking
        {
            s.failed_checks += 1;
            if s.failed_checks >= CHECKS {
                self.confirm_dead(now, id);
            } else {
                self.urgent.push_back(id);
            }
            return;
        }
        let incarnation = r.incarnation;
        if self.accuse(now, id, incarnation, Some(self.id)) {
            let update = Update {
                accuser: Some(self.id),
                ..self.update_of(id, &self.members[&id])
            };
            self.rumors.push(update, Class::Failure);
        }
    }

    /// Records that `accuser` suspects member `id` at `incarnation`: starts
    /// a suspicion, or adds a confirmation to the running one and shortens
    /// its timeout. Returns whether anything changed, so that the news is
    /// passed on.
    fn accuse(
        &mut self,
        now: Duration,
        id: WorkerId,
        incarnation: u64,
        accuser: Option<WorkerId>,
    ) -> bool {
        let Some(r) = self.members.get(&id) else {
            return false;
        };
        let (status, current) = (r.status, r.incarnation);
        let n = self.len();
        let fresh = match status {
            Status::Alive => incarnation >= current,
            Status::Suspect => incarnation > current,
            Status::Dead | Status::Left => false,
        };
        if fresh {
            self.set_status(now, id, incarnation, Status::Suspect);
            self.suspects.insert(
                id,
                Suspicion {
                    since: now,
                    accusers: accuser.into_iter().collect(),
                    deadline: now + self.config.suspicion_timeout_after(n, 0),
                    checking: false,
                    failed_checks: 0,
                },
            );
            if status == Status::Alive {
                self.out.events.push(Event::Suspected(id));
            }
            if accuser != Some(self.id) {
                self.maybe_confirm(id);
            }
            return true;
        }
        if status != Status::Suspect || incarnation != current {
            return false;
        }
        let (Some(accuser), Some(s)) = (accuser, self.suspects.get_mut(&id)) else {
            return false;
        };
        if !s.accusers.insert(accuser) {
            return false;
        }
        let confirmations = s.accusers.len() - 1;
        s.deadline = s.since + self.config.suspicion_timeout_after(n, confirmations);
        true
    }

    /// A suspicion timed out. If enough members confirmed it, the suspect
    /// is declared dead. Otherwise this member gives its verdict only on
    /// its own evidence: it probes the suspect again, out of turn, and
    /// declares it dead only if [`CHECKS`] such probes in a row fail. A suspect that
    /// refuted the suspicion answers the probe with its new incarnation,
    /// which reaches members that missed the refutation.
    fn suspicion_expired(&mut self, now: Duration, id: WorkerId) {
        let k = self
            .config
            .suspicion_confirmations
            .min(self.len().saturating_sub(2));
        let Some(s) = self.suspects.get_mut(&id) else {
            return;
        };
        if s.accusers.len() > k.max(1) {
            self.confirm_dead(now, id);
            return;
        }
        // The check decides; until it runs, only a confirmation or gossip
        // can end the suspicion.
        s.deadline = Duration::MAX;
        if !s.checking {
            s.checking = true;
            self.urgent.push_back(id);
        }
    }

    /// Declares a suspect dead.
    fn confirm_dead(&mut self, now: Duration, id: WorkerId) {
        let Some(r) = self.members.get(&id) else {
            return;
        };
        if r.status != Status::Suspect {
            return;
        }
        let incarnation = r.incarnation;
        self.set_status(now, id, incarnation, Status::Dead);
        let update = self.update_of(id, &self.members[&id]);
        self.rumors.push(update, Class::Failure);
        self.out.events.push(Event::Died(id));
    }

    fn apply_all(&mut self, now: Duration, updates: Vec<Update>) {
        for u in updates {
            self.apply(now, u);
        }
    }

    /// Merges one update into the member list. Updates that change
    /// anything are passed on as rumors.
    fn apply(&mut self, now: Duration, u: Update) {
        if u.id == self.id {
            self.apply_about_me(u);
            return;
        }
        let Some(r) = self.members.get(&u.id) else {
            match u.status {
                Status::Alive => {
                    self.members.insert(
                        u.id,
                        Record {
                            incarnation: u.incarnation,
                            status: Status::Alive,
                            addr: u.addr.clone(),
                            meta: u.meta.clone(),
                        },
                    );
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
                    self.graves.push_back((now, u.id, u.incarnation));
                    self.members.insert(
                        u.id,
                        Record {
                            incarnation: u.incarnation,
                            status: u.status,
                            addr: u.addr,
                            meta: u.meta,
                        },
                    );
                }
                // Not enough to add a member; its alive update or the next
                // full-list exchange will bring it.
                Status::Suspect => {}
            }
            return;
        };
        let (old_status, old_incarnation) = (r.status, r.incarnation);
        if u.status == Status::Suspect {
            if self.accuse(now, u.id, u.incarnation, u.accuser) {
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
                self.set_status(now, u.id, u.incarnation, Status::Alive);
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
                self.set_status(now, u.id, u.incarnation, Status::Dead);
                if was_in {
                    self.out.events.push(Event::Died(u.id));
                }
            }
            Status::Left => {
                self.set_status(now, u.id, u.incarnation, Status::Left);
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
                    // Lifeguard: being suspected while alive hints that
                    // this member is slow to answer.
                    self.adjust_health(1);
                    self.rumors.push(self.self_update(), Class::Refutation);
                    self.out.events.push(Event::Refuted {
                        incarnation: self.incarnation,
                    });
                }
            }
        }
    }

    fn collect_graves(&mut self, now: Duration) {
        while let Some(&(t, id, incarnation)) = self.graves.front() {
            if t + self.config.tombstone_ttl > now {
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
/// same digest for the same member set, in any order.
fn mix(id: WorkerId) -> u64 {
    let mut z = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A member's site from its metadata, "" without one.
fn site(meta: &Meta) -> &str {
    meta.get(SITE_KEY).map_or("", String::as_str)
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

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn new(id: WorkerId) -> Membership {
        Membership::new(
            id,
            format!("test://{id}"),
            Meta::new(),
            Config::default(),
            1,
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

    #[test]
    fn join_through_any_member_returns_the_list() {
        let mut a = new(1);
        a.join(at(0), []);
        a.receive(
            at(0),
            3,
            Message::Gossip {
                gossip: vec![alive(3, 0)],
            },
        );
        let mut b = new(2);
        let out = b.join(at(0), ["test://1".to_string()]);
        assert_eq!(out.messages.len(), 1);
        assert_eq!(out.messages[0].addr.as_deref(), Some("test://1"));
        let out = a.receive(at(1), 2, out.messages[0].message.clone());
        assert_eq!(out.events, vec![Event::Joined(2)]);
        let reply = out.messages[0].clone();
        assert_eq!(reply.to, Some(2));
        let out = b.receive(at(2), 1, reply.message);
        assert!(b.is_joined());
        assert_eq!(out.events.len(), 2);
        assert_eq!(b.view().members(), &[1, 2, 3]);
        assert_eq!(a.view().members(), &[1, 2, 3]);
    }

    /// A worker restarts with the same id, so with incarnation 0, while the
    /// group remembers its earlier life at a higher incarnation: alive, or
    /// declared dead. The list it gets back names its earlier life, and it
    /// refutes it with a higher incarnation, which brings it back.
    #[test]
    fn a_member_that_restarts_with_its_id_is_admitted_again() {
        for earlier in [Status::Alive, Status::Dead, Status::Left] {
            let mut a = new(1);
            a.join(at(0), []);
            let old = Update {
                addr: "test://old".into(),
                ..with(alive(2, 7), earlier)
            };
            a.receive(at(0), 3, Message::Gossip { gossip: vec![old] });
            assert_eq!(a.view().members().contains(&2), earlier.in_view());

            let mut b = new(2);
            let out = b.join(at(10), ["test://1".to_string()]);
            let out = a.receive(at(11), 2, out.messages[0].message.clone());
            let out = b.receive(at(12), 1, out.messages[0].message.clone());
            assert!(b.is_joined());
            assert_eq!(b.incarnation(), 8, "after {earlier:?}");
            assert!(out.events.contains(&Event::Joined(1)));
            // Its next message carries the refutation.
            let gossip = b.gossip(Some(1));
            let out = a.receive(at(13), 2, Message::Gossip { gossip });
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
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![alive(2, 5)],
            },
        );
        let epoch = m.epoch();
        // Older news is ignored.
        m.receive(
            at(1),
            3,
            Message::Gossip {
                gossip: vec![with(alive(2, 4), Status::Dead)],
            },
        );
        assert_eq!(m.status(2), Some(Status::Alive));
        // Same incarnation: suspect beats alive, alive does not undo it.
        let out = m.receive(
            at(2),
            3,
            Message::Gossip {
                gossip: vec![with(alive(2, 5), Status::Suspect)],
            },
        );
        assert_eq!(out.events, vec![Event::Suspected(2)]);
        m.receive(
            at(3),
            3,
            Message::Gossip {
                gossip: vec![alive(2, 5)],
            },
        );
        assert_eq!(m.status(2), Some(Status::Suspect));
        assert_eq!(m.epoch(), epoch, "a suspicion does not change the view");
        // A higher incarnation refutes.
        let out = m.receive(
            at(4),
            3,
            Message::Gossip {
                gossip: vec![alive(2, 6)],
            },
        );
        assert_eq!(out.events, vec![Event::Recovered(2)]);
        // Dead is final for that incarnation, and leaves the view.
        let out = m.receive(
            at(5),
            3,
            Message::Gossip {
                gossip: vec![with(alive(2, 6), Status::Dead)],
            },
        );
        assert_eq!(out.events, vec![Event::Died(2)]);
        assert_eq!(m.epoch(), epoch + 1);
        assert!(!m.view().contains(2));
        m.receive(
            at(6),
            3,
            Message::Gossip {
                gossip: vec![alive(2, 6)],
            },
        );
        assert_eq!(m.status(2), Some(Status::Dead));
        // Unless the member comes back with a higher incarnation.
        let out = m.receive(
            at(7),
            3,
            Message::Gossip {
                gossip: vec![alive(2, 7)],
            },
        );
        assert_eq!(out.events, vec![Event::Joined(2)]);
        assert_eq!(m.epoch(), epoch + 2);
    }

    #[test]
    fn a_suspicion_about_me_is_refuted() {
        let mut m = new(1);
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![alive(2, 0)],
            },
        );
        let out = m.receive(
            at(1),
            2,
            Message::Ping {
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
    fn a_silent_member_is_suspected_then_dead() {
        let mut m = new(1);
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![alive(2, 0)],
            },
        );
        m.receive(
            at(0),
            3,
            Message::Gossip {
                gossip: vec![alive(3, 0)],
            },
        );
        let mut events = Vec::new();
        let mut pinged = None;
        let mut asked = 0;
        let mut t = at(0);
        while t < at(30_000) {
            let out = m.tick(t);
            for o in &out.messages {
                match &o.message {
                    Message::Ping { target: 2, .. } => pinged = Some(t),
                    // Member 3 answers its own probes; asked to help, it
                    // cannot reach 2 either and says so.
                    Message::Ping { target: 3, seq, .. } => {
                        m.receive(
                            t,
                            3,
                            Message::Ack {
                                seq: *seq,
                                digest: 0,
                                gossip: vec![],
                            },
                        );
                    }
                    Message::PingReq {
                        target: 2,
                        seq,
                        nack_after_ms: Some(_),
                        ..
                    } => {
                        asked += 1;
                        m.receive(t, 3, Message::Nack { seq: *seq });
                    }
                    _ => {}
                }
            }
            events.extend(out.events);
            t += at(50);
        }
        assert!(pinged.is_some());
        assert!(asked >= 1, "indirect probes went out");
        assert!(events.contains(&Event::Suspected(2)));
        assert!(events.contains(&Event::Died(2)));
        assert_eq!(m.view().members(), &[1, 3]);
        assert_eq!(
            m.local_health(),
            0,
            "every helper nacked: not this member's fault"
        );
    }

    #[test]
    fn leaving_announces_itself() {
        let mut m = new(1);
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![alive(2, 0)],
            },
        );
        let out = m.leave(at(1));
        assert!(m.has_left());
        assert!(!m.view().contains(1));
        let Message::Gossip { gossip } = &out.messages[0].message else {
            panic!("expected gossip");
        };
        assert_eq!(gossip[0].status, Status::Left);
        let mut other = new(2);
        other.join(at(0), []);
        other.receive(
            at(1),
            1,
            Message::Gossip {
                gossip: vec![alive(1, 0)],
            },
        );
        let out = other.receive(at(2), 1, out.messages[0].message.clone());
        assert_eq!(out.events, vec![Event::Left(1)]);
    }

    #[test]
    fn tombstones_expire() {
        let mut m = new(1);
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![with(alive(2, 3), Status::Dead)],
            },
        );
        assert_eq!(m.status(2), Some(Status::Dead));
        m.tick(at(1_000) + m.config().tombstone_ttl);
        assert_eq!(m.status(2), None);
    }

    fn in_site(id: WorkerId, site: &str) -> Update {
        Update {
            meta: [(SITE_KEY.to_string(), site.to_string())].into(),
            ..alive(id, 0)
        }
    }

    /// Member 1 in site "a", with members 2 to 7 in sites a, a, b, b, c, c.
    fn three_sites() -> Membership {
        let mut m = Membership::new(
            1,
            "test://1",
            [(SITE_KEY.to_string(), "a".to_string())].into(),
            Config::default(),
            7,
        );
        m.join(at(0), []);
        let gossip = (2..=7)
            .map(|id| in_site(id, ["a", "b", "c"][(id as usize - 2) / 2]))
            .collect();
        m.receive(at(0), 2, Message::Gossip { gossip });
        m
    }

    /// Ticks `m` every 10 ms from `from` to `to`, handing every message to
    /// `answer`, which returns the answers to deliver at once.
    fn drive(
        m: &mut Membership,
        from: u64,
        to: u64,
        mut answer: impl FnMut(Duration, &Outgoing) -> Vec<(WorkerId, Message)>,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        let mut t = from;
        while t < to {
            let out = m.tick(at(t));
            events.extend(out.events);
            for o in &out.messages {
                for (from, reply) in answer(at(t), o) {
                    events.extend(m.receive(at(t), from, reply).events);
                }
            }
            t += 10;
        }
        events
    }

    fn ack(seq: u64) -> Message {
        Message::Ack {
            seq,
            digest: 0,
            gossip: vec![],
        }
    }

    #[test]
    fn missing_nacks_raise_local_health_and_delay_the_accusation() {
        let mut m = new(1);
        m.join(at(0), []);
        let gossip = (2..=5).map(|id| alive(id, 0)).collect();
        m.receive(at(0), 2, Message::Gossip { gossip });
        // The first probe goes unanswered, and no helper nacks: the fault
        // may be this member's.
        let mut first = None;
        let events = drive(&mut m, 0, 3_000, |_, o| {
            if let Message::Ping { target, seq, .. } = o.message
                && first.is_none()
            {
                first = Some((target, seq));
            }
            vec![]
        });
        let (target, seq) = first.expect("a probe went out");
        assert!(m.local_health() >= 3, "health {}", m.local_health());
        assert!(
            !events.contains(&Event::Suspected(target)),
            "the probe waits once more before accusing"
        );
        // Its answer was only late: no suspicion, and health improves.
        let health = m.local_health();
        let out = m.receive(at(3_000), target, ack(seq));
        assert!(out.events.is_empty());
        assert_eq!(m.local_health(), health - 1);
    }

    #[test]
    fn nacks_make_a_failed_probe_conclusive() {
        let mut m = new(1);
        m.join(at(0), []);
        let gossip = (2..=5).map(|id| alive(id, 0)).collect();
        m.receive(at(0), 2, Message::Gossip { gossip });
        let mut first = None;
        let events = drive(&mut m, 0, 1_600, |_, o| match o.message {
            Message::Ping { target, .. } if first.is_none() || first == Some(target) => {
                first = Some(target);
                vec![]
            }
            Message::Ping { seq, target, .. } => vec![(target, ack(seq))],
            Message::PingReq {
                seq,
                nack_after_ms: Some(_),
                ..
            } => {
                vec![(o.to.expect("helper"), Message::Nack { seq })]
            }
            _ => vec![],
        });
        let target = first.expect("a probe went out");
        assert!(events.contains(&Event::Suspected(target)));
        assert_eq!(m.local_health(), 0);
    }

    #[test]
    fn a_helper_nacks_when_the_requester_asked_even_if_late() {
        let mut m = new(1);
        m.join(at(0), []);
        let gossip = vec![alive(2, 0), alive(3, 0)];
        m.receive(at(0), 2, Message::Gossip { gossip });
        // An unhealthy requester asks for a nack after 3 s, later than this
        // member would wait for its own probe.
        m.receive(
            at(10),
            2,
            Message::PingReq {
                seq: 77,
                target: 3,
                target_addr: "test://3".into(),
                nack_after_ms: Some(3_000),
                gossip: vec![],
            },
        );
        let mut nacked = None;
        drive(&mut m, 20, 4_000, |t, o| {
            if o.message == (Message::Nack { seq: 77 }) {
                assert_eq!(o.to, Some(2));
                nacked = Some(t);
            }
            vec![]
        });
        let t = nacked.expect("the nack went out");
        assert!(t >= at(3_010) && t < at(3_100), "{t:?}");
    }

    #[test]
    fn a_late_tick_holds_verdicts_until_the_queue_is_handled() {
        let mut m = new(1);
        m.join(at(0), []);
        m.receive(
            at(0),
            2,
            Message::Gossip {
                gossip: vec![alive(2, 0)],
            },
        );
        let mut probe = None;
        drive(&mut m, 0, 1_000, |_, o| {
            if let Message::Ping { seq, .. } = o.message {
                probe = Some(seq);
            }
            vec![]
        });
        let seq = probe.expect("a probe went out");
        // The process stops for 3 s. Its first tick afterwards gives no
        // verdict; the ack that waited in its queue then arrives.
        let out = m.tick(at(4_000));
        assert!(out.events.is_empty(), "{:?}", out.events);
        assert!(m.local_health() >= 1);
        let out = m.receive(at(4_001), 2, ack(seq));
        assert!(out.events.is_empty());
        let out = m.tick(at(5_200));
        assert!(!out.events.contains(&Event::Suspected(2)));
    }

    #[test]
    fn probes_stay_mostly_inside_the_site() {
        let mut m = three_sites();
        let mut local = 0;
        let mut remote = 0;
        drive(&mut m, 0, 200_000, |_, o| match o.message {
            Message::Ping { seq, target, .. } => {
                if target <= 3 {
                    local += 1;
                } else {
                    remote += 1;
                }
                vec![(target, ack(seq))]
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
    fn helpers_come_from_the_target_site_and_one_from_mine() {
        let mut m = three_sites();
        let mut groups: BTreeMap<u64, (WorkerId, Vec<WorkerId>)> = BTreeMap::new();
        drive(&mut m, 0, 30_000, |_, o| match &o.message {
            // Member 4, in site b, never answers.
            Message::Ping { target: 4, .. } => vec![],
            Message::Ping { seq, target, .. } => vec![(*target, ack(*seq))],
            Message::PingReq { target, seq, .. } => {
                let helper = o.to.expect("helper");
                groups
                    .entry(*seq)
                    .or_insert((*target, vec![]))
                    .1
                    .push(helper);
                vec![(helper, Message::Nack { seq: *seq })]
            }
            _ => vec![],
        });
        let (target, helpers) = groups.values().next().expect("an indirect probe");
        assert_eq!(*target, 4);
        assert_eq!(helpers.len(), 3);
        // Site b has one other member, 5; one helper is from this member's
        // site a (2 or 3); the third is from anywhere else.
        assert!(helpers.contains(&5), "{helpers:?}");
        assert!(helpers.iter().any(|&h| h == 2 || h == 3), "{helpers:?}");
    }

    #[test]
    fn timeouts_are_learned_per_site() {
        let mut m = three_sites();
        let mut pending: Vec<(Duration, WorkerId, u64)> = Vec::new();
        let mut t = 0;
        while t < 120_000 {
            let now = at(t);
            let out = m.tick(now);
            for o in out.messages {
                if let Message::Ping { seq, target, .. } = o.message {
                    // 2 ms round trips inside site a, 250 ms to b and c.
                    let rtt = if target <= 3 { 2 } else { 250 };
                    pending.push((now + at(rtt), target, seq));
                }
            }
            for (_, from, seq) in pending.extract_if(.., |(due, _, _)| *due <= now) {
                m.receive(now, from, ack(seq));
            }
            t += 1;
        }
        let c = Config::default();
        assert_eq!(m.probe_timeout_for(Some("a")), c.probe_timeout_min);
        let far = m.probe_timeout_for(Some("b"));
        assert!(
            far > at(250) && far < c.probe_timeout,
            "learned {far:?} for site b"
        );
        assert_eq!(m.probe_timeout_for(Some("elsewhere")), c.probe_timeout);
    }

    #[test]
    fn bounds_grow_with_log_n() {
        let c = Config::default();
        assert_eq!(c.suspicion_timeout(5), Duration::from_secs(4));
        assert_eq!(c.suspicion_timeout(1000), Duration::from_secs(12));
        assert_eq!(c.retransmit_limit(50), 8);
        assert_eq!(c.retransmit_limit(1000), 16);
        assert_eq!(c.sync_interval_for(10), Duration::from_secs(30));
        assert_eq!(c.sync_interval_for(1000), Duration::from_secs(150));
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
