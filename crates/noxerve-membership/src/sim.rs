//! A deterministic simulated network, to test whole clusters in one thread.
//!
//! [`Sim`] holds many [`Membership`] state machines and delivers their
//! messages with a random latency and a random loss rate, in virtual time.
//! Everything random comes from one seed, so a run can be repeated exactly.
//! It counts messages, bytes, and wrong verdicts (a member suspected or
//! declared dead while it is in fact running), which is what the tests and
//! `noxerve-sim` check.
//!
//! Members can be placed in sites, with a separate latency between sites,
//! and individual members can be slowed down: they take longer to handle
//! each message and stall from time to time (see [`Slowness`]). A member can
//! also lose a share of the messages sent to it (ingress loss), and the
//! whole network can be changed while the cluster runs, to slow it down
//! uniformly.

use crate::{
    Config, Event, Membership, Message, Meta, Outgoing, Rng, SITE_KEY, Status, decode, encode,
};
use noxerve_placement::WorkerId;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::time::Duration;

/// The simulated network.
#[derive(Clone, Debug)]
pub struct NetConfig {
    /// The shortest one-way latency.
    pub latency_min: Duration,
    /// The longest one-way latency. Each message gets a uniform random
    /// latency in between, so messages can overtake each other.
    pub latency_max: Duration,
    /// The shortest one-way latency between members of different sites
    /// (both with a site).
    pub site_latency_min: Duration,
    /// The longest one-way latency between members of different sites.
    pub site_latency_max: Duration,
    /// The probability that a message is lost, from 0 to 1.
    pub loss: f64,
    /// How long a member takes to handle one message. Messages wait in
    /// order while it is busy. Zero, the default, handles them at once.
    pub handling: Duration,
    /// Whether to encode every message to bytes and decode it on arrival.
    /// Slower, but it tests the wire format and counts bytes.
    pub encode: bool,
}

impl Default for NetConfig {
    /// 1 to 10 ms latency, the same between sites, no loss, no handling
    /// time, messages encoded.
    fn default() -> Self {
        Self {
            latency_min: Duration::from_millis(1),
            latency_max: Duration::from_millis(10),
            site_latency_min: Duration::from_millis(1),
            site_latency_max: Duration::from_millis(10),
            loss: 0.0,
            handling: Duration::ZERO,
            encode: true,
        }
    }
}

/// How a slow member differs from the others: a weak machine, or one shared
/// with heavier work.
#[derive(Clone, Debug)]
pub struct Slowness {
    /// It takes this many times [`NetConfig::handling`] per message.
    pub factor: f64,
    /// The mean time between the end of one stall and the start of the
    /// next; each gap is uniform between half and one and a half times it.
    pub stall_every: Duration,
    /// The shortest stall.
    pub stall_min: Duration,
    /// The longest stall. Each stall lasts a uniform random time in
    /// between. Half the stalls, at random, pause the whole process: its
    /// timers fire late too. The others starve only its message handling,
    /// so its timers fire on time while answers wait.
    pub stall_max: Duration,
}

#[derive(Clone, Copy, Debug)]
struct Stall {
    start: Duration,
    end: Duration,
    pause: bool,
}

struct Slow {
    spec: Slowness,
    stalls: std::collections::VecDeque<Stall>,
    next_start: Duration,
}

impl Slow {
    /// The stall that covers time `t`, if any. Stalls are generated as
    /// needed; those that ended before `now` are forgotten.
    fn at(&mut self, now: Duration, t: Duration, rng: &mut Rng) -> Option<Stall> {
        while self.stalls.front().is_some_and(|s| s.end <= now) {
            self.stalls.pop_front();
        }
        while self.next_start <= t {
            let spec = &self.spec;
            let length = spec.stall_min
                + spec
                    .stall_max
                    .saturating_sub(spec.stall_min)
                    .mul_f64(rng.unit());
            let stall = Stall {
                start: self.next_start,
                end: self.next_start + length,
                pause: rng.chance(0.5),
            };
            self.stalls.push_back(stall);
            self.next_start = stall.end + spec.stall_every.mul_f64(0.5 + rng.unit());
        }
        self.stalls
            .iter()
            .find(|s| s.start <= t && t < s.end)
            .copied()
    }
}

/// Counters over a whole run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Messages sent, lost ones included.
    pub messages: u64,
    /// Encoded bytes sent (0 when encoding is off).
    pub bytes: u64,
    /// Messages lost, or sent to an address nobody has.
    pub dropped: u64,
    /// Messages sent, by kind.
    pub by_kind: BTreeMap<&'static str, u64>,
    /// Encoded bytes sent, by kind.
    pub bytes_by_kind: BTreeMap<&'static str, u64>,
    /// Suspicions of members that were running, counted once per member
    /// and incarnation however many members heard of them.
    pub false_suspicions: u64,
    /// Death verdicts on members that were running.
    pub false_deaths: u64,
    /// The part of `false_suspicions` about slowed-down members.
    pub false_suspicions_of_slow: u64,
    /// The part of `false_deaths` about slowed-down members.
    pub false_deaths_of_slow: u64,
    /// Messages sent between members of different sites.
    pub cross_site_messages: u64,
    /// `false_suspicions`, by suspected member.
    pub false_suspicions_of: BTreeMap<WorkerId, u64>,
    /// `false_deaths`, by member declared dead.
    pub false_deaths_of: BTreeMap<WorkerId, u64>,
}

/// A recorded event: when, who noticed, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Virtual time.
    pub at: Duration,
    /// The member that emitted the event.
    pub observer: WorkerId,
    /// The event.
    pub event: Event,
}

struct Node {
    m: Membership,
    up: bool,
    started: bool,
    isolated: bool,
    sent: u64,
    tick_at: Option<Duration>,
    site: Option<String>,
    slow: Option<Slow>,
    /// The share of the messages sent to it that are lost on the way in.
    ingress_loss: f64,
    /// When it is done with the messages it has already received.
    free_at: Duration,
}

enum Payload {
    Message(Message),
    Bytes(Vec<u8>),
}

enum Action {
    Tick(WorkerId),
    Deliver {
        from: WorkerId,
        to: WorkerId,
        payload: Payload,
    },
}

struct Scheduled {
    at: Duration,
    seq: u64,
    action: Action,
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}
impl Eq for Scheduled {}
impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Scheduled {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.at, self.seq).cmp(&(other.at, other.seq))
    }
}

/// A cluster on a simulated network. See the module documentation.
pub struct Sim {
    now: Duration,
    rng: Rng,
    net: NetConfig,
    nodes: BTreeMap<WorkerId, Node>,
    gone: BTreeSet<WorkerId>,
    suspected: BTreeSet<(WorkerId, u64)>,
    by_addr: HashMap<String, WorkerId>,
    queue: BinaryHeap<Reverse<Scheduled>>,
    seq: u64,
    stats: Stats,
    records: Vec<Record>,
}

impl Sim {
    /// An empty cluster at virtual time zero.
    pub fn new(seed: u64, net: NetConfig) -> Self {
        Self {
            now: Duration::ZERO,
            rng: Rng::new(seed),
            net,
            nodes: BTreeMap::new(),
            gone: BTreeSet::new(),
            suspected: BTreeSet::new(),
            by_addr: HashMap::new(),
            queue: BinaryHeap::new(),
            seq: 0,
            stats: Stats::default(),
            records: Vec::new(),
        }
    }

    /// The link address the simulator gives worker `id`.
    pub fn addr(id: WorkerId) -> String {
        format!("sim://{id}")
    }

    /// Adds worker `id`, not started yet.
    pub fn add(&mut self, id: WorkerId, config: Config) {
        self.add_with(id, config, Meta::new());
    }

    /// Adds worker `id` on a node at `site`, not started yet.
    pub fn add_in_site(&mut self, id: WorkerId, config: Config, site: &str) {
        let meta = [(SITE_KEY.to_string(), site.to_string())].into();
        self.add_with(id, config, meta);
    }

    fn add_with(&mut self, id: WorkerId, config: Config, meta: Meta) {
        let seed = self.rng.next_u64();
        let site = meta.get(SITE_KEY).cloned();
        let m = Membership::new(id, Self::addr(id), meta, config, seed);
        self.by_addr.insert(m.addr().to_string(), id);
        self.nodes.insert(
            id,
            Node {
                m,
                up: true,
                started: false,
                isolated: false,
                sent: 0,
                tick_at: None,
                site,
                slow: None,
                ingress_loss: 0.0,
                free_at: Duration::ZERO,
            },
        );
    }

    /// Slows worker `id` down from now on.
    pub fn slow_down(&mut self, id: WorkerId, slowness: Slowness) {
        let first = slowness.stall_every.mul_f64(self.rng.unit());
        let node = self.nodes.get_mut(&id).expect("known worker");
        node.slow = Some(Slow {
            spec: slowness,
            stalls: Default::default(),
            next_start: self.now + first,
        });
    }

    /// Whether worker `id` was slowed down.
    pub fn is_slow(&self, id: WorkerId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.slow.is_some())
    }

    /// The site of worker `id`'s node.
    pub fn site(&self, id: WorkerId) -> Option<&str> {
        self.nodes.get(&id).and_then(|n| n.site.as_deref())
    }

    /// Starts worker `id` and joins it through `seeds` (none: it starts a
    /// new cluster).
    pub fn start(&mut self, id: WorkerId, seeds: Vec<String>) {
        let now = self.now;
        let node = self.nodes.get_mut(&id).expect("add the worker first");
        node.started = true;
        let out = node.m.join(now, seeds);
        self.handle(id, out, false);
    }

    /// Stops worker `id` abruptly: it sends and answers nothing more.
    pub fn crash(&mut self, id: WorkerId) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.up = false;
        }
        self.gone.insert(id);
    }

    /// Makes worker `id` leave gracefully. It keeps answering probes.
    pub fn leave(&mut self, id: WorkerId) {
        let now = self.now;
        let node = self.nodes.get_mut(&id).expect("known worker");
        let out = node.m.leave(now);
        self.gone.insert(id);
        self.handle(id, out, false);
    }

    /// Cuts worker `id` off the network, or reconnects it. Unlike a crash,
    /// the worker keeps running, and a verdict against it counts as false.
    pub fn isolate(&mut self, id: WorkerId, isolated: bool) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.isolated = isolated;
        }
    }

    /// Changes the loss rate from now on.
    pub fn set_loss(&mut self, loss: f64) {
        self.net.loss = loss;
    }

    /// Makes worker `id` lose this share of the messages sent to it, from
    /// now on, on top of the network's loss. Its own messages go out as
    /// usual.
    pub fn set_ingress_loss(&mut self, id: WorkerId, loss: f64) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.ingress_loss = loss;
        }
    }

    /// The network as it is now.
    pub fn net(&self) -> &NetConfig {
        &self.net
    }

    /// Replaces the network from now on: latencies, loss and handling time
    /// for messages sent from now on.
    pub fn set_net(&mut self, net: NetConfig) {
        self.net = net;
    }

    /// The current virtual time.
    pub fn now(&self) -> Duration {
        self.now
    }

    /// Worker `id`'s state machine.
    pub fn member(&self, id: WorkerId) -> &Membership {
        &self.nodes[&id].m
    }

    /// The workers that are started, running, and have not left.
    pub fn running(&self) -> Vec<WorkerId> {
        self.nodes
            .iter()
            .filter(|(id, n)| n.started && n.up && !self.gone.contains(id))
            .map(|(&id, _)| id)
            .collect()
    }

    /// Messages sent by each worker so far.
    pub fn sent_by(&self, id: WorkerId) -> u64 {
        self.nodes.get(&id).map_or(0, |n| n.sent)
    }

    /// The counters.
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Recorded events: suspicions, recoveries, deaths, departures and
    /// refutations (joins and updates are not recorded, to save memory).
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// Whether every running worker's view holds exactly the running
    /// workers.
    pub fn converged(&self) -> bool {
        let running = self.running();
        let all = |id: &WorkerId| self.nodes[id].m.len() == running.len();
        // Cheap check first: the sizes must match.
        running.iter().all(all)
            && running
                .iter()
                .all(|id| self.nodes[id].m.view().members() == running.as_slice())
    }

    /// Whether every running worker has dropped `subject` from its view.
    pub fn all_dropped(&self, subject: WorkerId) -> bool {
        self.running().iter().all(|&id| {
            id == subject
                || !self.nodes[&id]
                    .m
                    .status(subject)
                    .is_some_and(Status::in_view)
        })
    }

    /// How long after `since` the last member of `victim`'s site, and the
    /// last member of the other sites, dropped `victim` from its view (by a
    /// death verdict or a departure), from the records. Zero for a group
    /// with no such record.
    pub fn drop_times(&self, victim: WorkerId, since: Duration) -> (Duration, Duration) {
        let site = self.site(victim);
        let (mut inside, mut across) = (Duration::ZERO, Duration::ZERO);
        for r in &self.records {
            if r.at >= since && matches!(r.event, Event::Died(v) | Event::Left(v) if v == victim) {
                let t = r.at - since;
                if self.site(r.observer) == site {
                    inside = inside.max(t);
                } else {
                    across = across.max(t);
                }
            }
        }
        (inside, across)
    }

    /// Runs until virtual time `end`.
    pub fn run_until(&mut self, end: Duration) {
        while self.queue.peek().is_some_and(|Reverse(s)| s.at <= end) {
            let Reverse(s) = self.queue.pop().expect("peeked");
            self.now = s.at;
            self.process(s);
        }
        self.now = self.now.max(end);
    }

    /// Runs for `d` of virtual time.
    pub fn run_for(&mut self, d: Duration) {
        self.run_until(self.now + d);
    }

    /// Runs until `done` holds, checking every `step`, for at most `limit`.
    /// Returns how long it took, or `None` if `limit` passed first.
    pub fn run_until_true(
        &mut self,
        limit: Duration,
        step: Duration,
        mut done: impl FnMut(&Sim) -> bool,
    ) -> Option<Duration> {
        let start = self.now;
        loop {
            if done(self) {
                return Some(self.now - start);
            }
            if self.now - start >= limit {
                return None;
            }
            self.run_for(step);
        }
    }

    fn process(&mut self, s: Scheduled) {
        let now = self.now;
        match s.action {
            Action::Tick(id) => {
                let node = self.nodes.get_mut(&id).expect("known worker");
                if !node.up || node.tick_at != Some(s.at) {
                    return;
                }
                // A paused process runs its timers when the pause ends,
                // before the messages that queued up.
                if let Some(slow) = &mut node.slow
                    && let Some(stall) = slow.at(now, now, &mut self.rng)
                    && stall.pause
                {
                    node.tick_at = Some(stall.end);
                    self.schedule(stall.end, Action::Tick(id));
                    return;
                }
                node.tick_at = None;
                let out = node.m.tick(now);
                self.handle(id, out, true);
            }
            Action::Deliver { from, to, payload } => {
                let Some(node) = self.nodes.get_mut(&to) else {
                    return;
                };
                if !node.up || !node.started || node.isolated {
                    self.stats.dropped += 1;
                    return;
                }
                let message = match payload {
                    Payload::Message(m) => m,
                    Payload::Bytes(b) => decode(&b).expect("the simulator sends valid bytes"),
                };
                let out = node.m.receive(now, from, message);
                self.handle(to, out, false);
            }
        }
    }

    fn schedule(&mut self, at: Duration, action: Action) {
        self.seq += 1;
        self.queue.push(Reverse(Scheduled {
            at,
            seq: self.seq,
            action,
        }));
    }

    fn handle(&mut self, id: WorkerId, out: crate::Output, after_tick: bool) {
        for o in out.messages {
            self.send(id, o);
        }
        for event in out.events {
            match event {
                Event::Suspected(s) if self.is_running(s) => {
                    let incarnation = self.nodes[&s].m.incarnation();
                    if self.suspected.insert((s, incarnation)) {
                        self.stats.false_suspicions += 1;
                        *self.stats.false_suspicions_of.entry(s).or_default() += 1;
                        if self.is_slow(s) {
                            self.stats.false_suspicions_of_slow += 1;
                        }
                    }
                }
                Event::Died(s) if self.is_running(s) => {
                    self.stats.false_deaths += 1;
                    *self.stats.false_deaths_of.entry(s).or_default() += 1;
                    if self.is_slow(s) {
                        self.stats.false_deaths_of_slow += 1;
                    }
                }
                Event::Joined(_) | Event::Updated(_) => continue,
                _ => {}
            }
            self.records.push(Record {
                at: self.now,
                observer: id,
                event,
            });
        }
        // Make sure the worker is ticked by its next deadline.
        let now = self.now;
        let node = self.nodes.get_mut(&id).expect("known worker");
        if let Some(mut deadline) = node.m.next_deadline() {
            if after_tick && deadline <= now {
                // Never spin at one instant.
                deadline = now + Duration::from_millis(1);
            }
            let deadline = deadline.max(now);
            if node.tick_at.is_none_or(|t| deadline < t) {
                node.tick_at = Some(deadline);
                self.schedule(deadline, Action::Tick(id));
            }
        }
    }

    fn is_running(&self, id: WorkerId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.up) && !self.gone.contains(&id)
    }

    fn send(&mut self, from: WorkerId, o: Outgoing) {
        self.stats.messages += 1;
        *self.stats.by_kind.entry(o.message.kind()).or_default() += 1;
        let sender = self.nodes.get_mut(&from).expect("known worker");
        sender.sent += 1;
        let isolated = sender.isolated;
        let to = match &o.addr {
            Some(addr) => self.by_addr.get(addr).copied(),
            None => o.to,
        };
        let payload = if self.net.encode {
            let bytes = encode(&o.message);
            self.stats.bytes += bytes.len() as u64;
            *self
                .stats
                .bytes_by_kind
                .entry(o.message.kind())
                .or_default() += bytes.len() as u64;
            Payload::Bytes(bytes)
        } else {
            Payload::Message(o.message)
        };
        let lost = self.rng.chance(self.net.loss);
        let Some(to) = to else {
            self.stats.dropped += 1;
            return;
        };
        let ingress = self.nodes.get(&to).map_or(0.0, |n| n.ingress_loss);
        let lost = lost || self.rng.chance(ingress);
        let sites = (self.site(from), self.site(to));
        let cross = matches!(sites, (Some(a), Some(b)) if a != b);
        if cross {
            self.stats.cross_site_messages += 1;
        }
        if lost || isolated {
            self.stats.dropped += 1;
            return;
        }
        let (min, max) = if cross {
            (self.net.site_latency_min, self.net.site_latency_max)
        } else {
            (self.net.latency_min, self.net.latency_max)
        };
        let latency = min + max.saturating_sub(min).mul_f64(self.rng.unit());
        let at = self.handled_at(to, self.now + latency);
        self.schedule(at, Action::Deliver { from, to, payload });
    }

    /// When worker `to` handles a message that arrives at `arrival`: after
    /// the messages it already has, after any stall, and after its handling
    /// time.
    fn handled_at(&mut self, to: WorkerId, arrival: Duration) -> Duration {
        let now = self.now;
        let Some(node) = self.nodes.get_mut(&to) else {
            return arrival;
        };
        let mut handling = self.net.handling;
        if node.slow.is_none() && handling.is_zero() {
            return arrival;
        }
        let mut at = arrival.max(node.free_at);
        if let Some(slow) = &mut node.slow {
            handling = handling.mul_f64(slow.spec.factor);
            if let Some(stall) = slow.at(now, at, &mut self.rng) {
                at = stall.end;
            }
        }
        at += handling;
        node.free_at = at;
        at
    }
}
