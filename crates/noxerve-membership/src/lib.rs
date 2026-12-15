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
//!   `retransmit_mult × ceil(log10(n + 1))` times. Failure news goes first,
//!   then least-sent rumors, so the gossip per message stays bounded
//!   however large the cluster, and a burst of joins cannot delay a
//!   suspicion or a refutation.
//! - **Repair.** Pings and acks carry a digest of the sender's member set.
//!   A member whose probes keep meeting different digests for
//!   `repair_after` exchanges full lists with a peer; this is how a burst
//!   of joins converges. Every sync interval, each member also exchanges
//!   lists with one random member, which repairs anything gossip lost.
//! - **Join and leave.** A newcomer joins through *any* member it can reach:
//!   that member adds it, starts the rumor, and sends back its full list. A
//!   member that leaves tells a few members, and the news spreads like any
//!   rumor.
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
pub use wire::{DecodeError, Message, Meta, Status, Update, decode, encode};

use noxerve_placement::{View, WorkerId};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

/// Tuning. The defaults suit a local network or a data centre and follow
/// memberlist's LAN profile.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// One protocol period: the time between two probes started by the same
    /// member. Default 1 s.
    pub probe_interval: Duration,
    /// How long to wait for a direct ack before asking other members to
    /// probe. Must be shorter than `probe_interval`. Default 500 ms.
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
        }
    }
}

impl Config {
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
    indirect: bool,
}

#[derive(Clone, Copy, Debug)]
struct Forward {
    requester: WorkerId,
    seq: u64,
    expires: Duration,
}

#[derive(Clone, Debug)]
struct Joining {
    seeds: Vec<String>,
    next: usize,
    retry_at: Duration,
}

/// Rumors waiting to be piggybacked: one per member. Failure news
/// (suspicions, deaths, departures, refutations) goes before join and
/// metadata news, because suspicion timeouts race against it. Within each
/// class, least-sent rumors go first, and the newest among equals.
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

/// (class: 0 for failure news, 1 for the rest; times sent; newest first;
/// member).
type RumorKey = (u8, u32, Reverse<u64>, WorkerId);

impl Rumors {
    fn push(&mut self, update: Update, urgent: bool) {
        self.remove(update.id);
        let key = (u8::from(!urgent), 0, Reverse(self.next), update.id);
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
    order: Vec<WorkerId>,
    order_pos: usize,
    suspects: BTreeMap<WorkerId, Suspicion>,
    urgent: VecDeque<WorkerId>,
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
    /// `config.probe_interval`.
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
            order: Vec::new(),
            order_pos: 0,
            suspects: BTreeMap::new(),
            urgent: VecDeque::new(),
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
        if let Some(p) = &self.probe {
            let phase = if p.indirect {
                self.config.probe_interval
            } else {
                self.config.probe_timeout
            };
            next = next.min(p.sent + phase);
        } else {
            next = next.min(self.next_probe);
        }
        if let Some(j) = &self.join {
            next = next.min(j.retry_at);
        }
        if let Some(t) = self.suspects.values().map(|s| s.deadline).min() {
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
        self.rumors.push(self.self_update(), false);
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
        let me = self.self_update();
        self.rumors.push(me.clone(), true);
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
            self.rumors.push(self.self_update(), false);
        }
        self.take_output()
    }

    /// Advances timers: starts probes, escalates to indirect probes, turns
    /// failed probes into suspicions and expired suspicions into deaths,
    /// retries a join and starts the periodic full-list exchange. Call it at
    /// [`next_deadline`](Self::next_deadline), or more often.
    pub fn tick(&mut self, now: Duration) -> Output {
        self.init(now);
        if let Some(j) = &self.join
            && now >= j.retry_at
        {
            self.retry_join(now);
        }
        if !self.left {
            let expired: Vec<WorkerId> = self
                .suspects
                .iter()
                .filter(|(_, s)| s.deadline <= now)
                .map(|(&id, _)| id)
                .collect();
            for id in expired {
                self.suspicion_expired(now, id);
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
                gossip,
            } => {
                self.apply_all(now, gossip);
                if target != self.id {
                    let own = self.next_seq();
                    self.forwards.insert(
                        own,
                        Forward {
                            requester: from,
                            seq,
                            expires: now + self.config.probe_interval,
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
        if !self.started {
            self.started = true;
            // Random phases keep members from probing in lockstep.
            self.next_probe = now + self.config.probe_interval.mul_f64(self.rng.unit());
            self.next_sync = now + self.config.sync_interval.mul_f64(1.0 + self.rng.unit());
        }
    }

    fn take_output(&mut self) -> Output {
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
        if let Some(p) = self.probe {
            if !p.indirect && now >= p.sent + self.config.probe_timeout {
                self.probe = Some(Probe {
                    indirect: true,
                    ..p
                });
                let addr = self.members.get(&p.target).map(|r| r.addr.clone());
                if let Some(target_addr) = addr {
                    for helper in self.pick_alive(self.config.indirect_checks, Some(p.target)) {
                        let gossip = self.gossip(Some(helper));
                        self.send(
                            helper,
                            Message::PingReq {
                                seq: p.seq,
                                target: p.target,
                                target_addr: target_addr.clone(),
                                gossip,
                            },
                        );
                    }
                }
            }
            if now >= p.sent + self.config.probe_interval {
                self.probe = None;
                self.suspect(now, p.target);
            }
        }
        if self.probe.is_none() && now >= self.next_probe {
            self.next_probe += self.config.probe_interval;
            if self.next_probe <= now {
                self.next_probe = now + self.config.probe_interval;
            }
            if let Some(target) = self.next_urgent().or_else(|| self.next_target()) {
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
                self.probe = Some(Probe {
                    target,
                    seq,
                    sent: now,
                    indirect: false,
                });
            }
        }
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

    /// A suspect whose timeout passed, to be probed out of turn.
    fn next_urgent(&mut self) -> Option<WorkerId> {
        while let Some(id) = self.urgent.pop_front() {
            if self.suspects.get(&id).is_some_and(|s| s.checking) {
                return Some(id);
            }
        }
        None
    }

    /// The next member to probe, from a shuffled round-robin list (SWIM's
    /// time-bounded completeness: each member is probed once per round).
    fn next_target(&mut self) -> Option<WorkerId> {
        loop {
            if self.order_pos >= self.order.len() {
                self.order = self
                    .members
                    .iter()
                    .filter(|(_, r)| r.status.in_view())
                    .map(|(&id, _)| id)
                    .collect();
                self.rng.shuffle(&mut self.order);
                self.order_pos = 0;
                if self.order.is_empty() {
                    return None;
                }
            }
            let id = self.order[self.order_pos];
            self.order_pos += 1;
            if self.members.get(&id).is_some_and(|r| r.status.in_view()) {
                return Some(id);
            }
        }
    }

    /// Puts a member that entered the view at a random place in the rest of
    /// the current round.
    fn add_to_order(&mut self, id: WorkerId) {
        self.order.push(id);
        let last = self.order.len() - 1;
        let j = self.order_pos + self.rng.index(self.order.len() - self.order_pos);
        self.order.swap(j, last);
    }

    /// Up to `count` distinct random members that are alive (not suspected),
    /// never `except`.
    fn pick_alive(&mut self, count: usize, except: Option<WorkerId>) -> Vec<WorkerId> {
        let mut picked = Vec::with_capacity(count);
        if count == 0 {
            return picked;
        }
        let mut seen = 0u64;
        for (&id, r) in &self.members {
            if r.status != Status::Alive || Some(id) == except {
                continue;
            }
            seen += 1;
            // Reservoir sampling: one pass, uniform choice.
            if picked.len() < count {
                picked.push(id);
            } else {
                let j = self.rng.below(seen) as usize;
                if j < count {
                    picked[j] = id;
                }
            }
        }
        picked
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
            self.rumors.push(update, true);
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
        self.rumors.push(update, true);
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
                        self.rumors.push(u, false);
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
                self.rumors.push(u, true);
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
        let urgent = u.status != Status::Alive || old_status == Status::Suspect;
        if urgent || !self.quiet {
            self.rumors.push(u, urgent);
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
                    self.rumors.push(self.self_update(), false);
                }
            }
            Status::Suspect | Status::Dead | Status::Left => {
                if u.incarnation >= self.incarnation {
                    self.incarnation = u.incarnation + 1;
                    self.rumors.push(self.self_update(), true);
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
                    // Member 3 answers its own probes but never helps.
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
                    Message::PingReq { target: 2, .. } => asked += 1,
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
            r.push(u(id), false);
        }
        let mut out = Vec::new();
        for _ in 0..10 {
            r.take(16, 16, 999, &mut out);
        }
        r.push(u(500), false);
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
