//! A deterministic simulated network, to test whole clusters in one thread.
//!
//! [`Sim`] holds many [`Membership`] state machines and delivers their
//! messages with a random latency and a random loss rate, in virtual time.
//! Everything random comes from one seed, so a run can be repeated exactly.
//! It counts messages, bytes, and wrong verdicts (a member suspected or
//! declared dead while it is in fact running), which is what the tests and
//! `noxerve-sim` check.
//!
//! The simulator plays the driver of each member: it ticks the member once
//! per round of the member's own loop ([`NetConfig::round`], at a random
//! phase, slower for a member given a slower pace), and it hands the member
//! every message that arrived before a tick ahead of the tick. Virtual time
//! exists only in the simulator: the state machines never see it.
//!
//! Members can be placed in clusters, with a separate latency between clusters,
//! and individual members can be slowed down: they take longer to handle
//! each message and stall from time to time (see [`Slowness`]), run their
//! loop at a slower pace ([`Sim::set_pace`]), or pause ([`Sim::pause`]). A
//! member can also lose a share of the messages sent to it (ingress loss),
//! the whole network can be changed while the cluster runs, to slow it
//! down uniformly, and the members can be split into sides of a partition
//! that later heals.

use crate::{
    CLUSTER_KEY, Config, Event, Membership, Message, Meta, Outgoing, Rng, Status, decode, encode,
};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::time::Duration;

/// The simulated network.
#[derive(Clone, Debug)]
pub struct NetConfig {
    /// The shortest one-way latency.
    pub latency_min: Duration,
    /// The longest one-way latency. Each message gets a uniform random
    /// latency in between, so messages can overtake each other.
    pub latency_max: Duration,
    /// The shortest one-way latency between members of different clusters
    /// (both with a cluster).
    pub cluster_latency_min: Duration,
    /// The longest one-way latency between members of different clusters.
    pub cluster_latency_max: Duration,
    /// The probability that a message is lost, from 0 to 1.
    pub loss: f64,
    /// How long a member takes to handle one message. Messages wait in
    /// order while it is busy. Zero, the default, handles them at once.
    pub handling: Duration,
    /// Whether to encode every message to bytes and decode it on arrival.
    /// Slower, but it tests the wire format and counts bytes.
    pub encode: bool,
    /// How long one round of a member's loop lasts: the simulated driver
    /// ticks each member once per round, at a phase of its own. Results
    /// are reported in rounds; the round only relates them to the
    /// latencies above.
    pub round: Duration,
}

impl Default for NetConfig {
    /// 1 to 10 ms latency, the same between clusters, no loss, no handling
    /// time, messages encoded, one round per second.
    fn default() -> Self {
        Self {
            latency_min: Duration::from_millis(1),
            latency_max: Duration::from_millis(10),
            cluster_latency_min: Duration::from_millis(1),
            cluster_latency_max: Duration::from_millis(10),
            loss: 0.0,
            handling: Duration::ZERO,
            encode: true,
            round: Duration::from_secs(1),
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
    /// loop stops too. The others starve only its message handling; its
    /// loop is due on time, but the driver hands over the messages that
    /// wait before it ticks.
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
    /// Messages sent between members of different clusters.
    pub cross_cluster_messages: u64,
    /// `false_suspicions`, by suspected member.
    pub false_suspicions_of: BTreeMap<WorkerId, u64>,
    /// `false_deaths`, by member declared dead.
    pub false_deaths_of: BTreeMap<WorkerId, u64>,
}

/// A suspicion one member began: when, by whom, of whom and of which
/// incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suspicion {
    /// Virtual time.
    pub at: Duration,
    /// The member that suspects.
    pub observer: WorkerId,
    /// The member suspected.
    pub suspect: WorkerId,
    /// Its incarnation suspected.
    pub incarnation: u64,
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
    /// Its side of a partition: messages between sides are lost.
    side: u32,
    sent: u64,
    /// The time of the next tick scheduled.
    tick_at: Option<Duration>,
    /// The length of its rounds.
    round: Duration,
    /// Paused until then: it handles nothing and does not tick.
    paused_until: Duration,
    cluster: Option<String>,
    slow: Option<Slow>,
    /// The share of the messages sent to it that are lost on the way in.
    ingress_loss: f64,
    /// When it is done with the messages it has already received.
    free_at: Duration,
    /// Messages on their way to it or waiting in its queue: (when they
    /// arrive, when it handles them), by delivery number.
    inbox: BTreeMap<u64, (Duration, Duration)>,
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

impl Action {
    /// At one instant, deliveries come before ticks.
    fn order(&self) -> u8 {
        match self {
            Action::Deliver { .. } => 0,
            Action::Tick(_) => 1,
        }
    }
}

struct Scheduled {
    at: Duration,
    seq: u64,
    action: Action,
}

impl Scheduled {
    fn key(&self) -> (Duration, u8, u64) {
        (self.at, self.action.order(), self.seq)
    }
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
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
        self.key().cmp(&other.key())
    }
}

/// A cluster on a simulated network. See the module documentation.
pub struct Sim {
    now: Duration,
    rng: Rng,
    /// The group's draw key: every member's draws are under it.
    key: DrawKey,
    net: NetConfig,
    nodes: BTreeMap<WorkerId, Node>,
    gone: BTreeSet<WorkerId>,
    suspected: BTreeSet<(WorkerId, u64)>,
    /// The paths cut on their own, each with the smaller id first.
    paths_cut: BTreeSet<(WorkerId, WorkerId)>,
    by_addr: BTreeMap<String, WorkerId>,
    queue: BinaryHeap<Reverse<Scheduled>>,
    seq: u64,
    stats: Stats,
    records: Vec<Record>,
    suspicions: Vec<Suspicion>,
}

impl Sim {
    /// An empty cluster at virtual time zero.
    pub fn new(seed: u64, net: NetConfig) -> Self {
        Self {
            now: Duration::ZERO,
            rng: Rng::new(seed),
            key: DrawKey::derive(&seed.to_be_bytes()),
            net,
            nodes: BTreeMap::new(),
            gone: BTreeSet::new(),
            suspected: BTreeSet::new(),
            paths_cut: BTreeSet::new(),
            by_addr: BTreeMap::new(),
            queue: BinaryHeap::new(),
            seq: 0,
            stats: Stats::default(),
            records: Vec::new(),
            suspicions: Vec::new(),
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

    /// Adds worker `id` on a node at `cluster`, not started yet.
    pub fn add_in_cluster(&mut self, id: WorkerId, config: Config, cluster: &str) {
        let meta = [(CLUSTER_KEY.to_string(), cluster.to_string())].into();
        self.add_with(id, config, meta);
    }

    fn add_with(&mut self, id: WorkerId, config: Config, meta: Meta) {
        // Each start of a worker is a new incarnation, drawn from the run's
        // own generator.
        let incarnation = self.rng.next_u64();
        let cluster = meta.get(CLUSTER_KEY).cloned();
        let draws = NodeDraws::new(self.key.clone(), id, incarnation);
        let m = Membership::new(id, Self::addr(id), meta, config, draws);
        self.by_addr.insert(m.addr().to_string(), id);
        let round = self.net.round;
        self.nodes.insert(
            id,
            Node {
                m,
                up: true,
                started: false,
                isolated: false,
                side: 0,
                sent: 0,
                tick_at: None,
                round,
                paused_until: Duration::ZERO,
                cluster,
                slow: None,
                ingress_loss: 0.0,
                free_at: Duration::ZERO,
                inbox: BTreeMap::new(),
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

    /// Makes worker `id`'s loop run `factor` times slower (or faster,
    /// below 1) than [`NetConfig::round`] from its next tick on.
    pub fn set_pace(&mut self, id: WorkerId, factor: f64) {
        let round = self.net.round.mul_f64(factor);
        let node = self.nodes.get_mut(&id).expect("known worker");
        node.round = round;
    }

    /// Pauses worker `id`'s whole process for `d`, as a stop signal or a
    /// virtual machine migration would: it handles no message and runs no
    /// round until then. Messages wait in its queue, and it handles them
    /// before its next round.
    pub fn pause(&mut self, id: WorkerId, d: Duration) {
        let until = self.now + d;
        let node = self.nodes.get_mut(&id).expect("known worker");
        node.paused_until = node.paused_until.max(until);
    }

    /// The length of one round of the simulated drivers' loops.
    pub fn round(&self) -> Duration {
        self.net.round
    }

    /// `d` in rounds of [`NetConfig::round`].
    pub fn rounds(&self, d: Duration) -> f64 {
        d.as_secs_f64() / self.net.round.as_secs_f64()
    }

    /// Whether worker `id` was slowed down.
    pub fn is_slow(&self, id: WorkerId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.slow.is_some())
    }

    /// The cluster of worker `id`'s node.
    pub fn cluster(&self, id: WorkerId) -> Option<&str> {
        self.nodes.get(&id).and_then(|n| n.cluster.as_deref())
    }

    /// Starts worker `id` and joins it through `seeds` (none: it starts a
    /// new cluster). Its loop runs its first round within one round, at a
    /// random phase.
    pub fn start(&mut self, id: WorkerId, seeds: Vec<String>) {
        let phase = self.rng.unit();
        let now = self.now;
        let node = self.nodes.get_mut(&id).expect("add the worker first");
        node.started = true;
        let first = now + node.round.mul_f64(phase);
        node.tick_at = Some(first);
        let out = node.m.join(seeds);
        self.schedule(first, Action::Tick(id));
        self.handle(id, out);
    }

    /// Stops worker `id` abruptly: it sends and answers nothing more.
    pub fn crash(&mut self, id: WorkerId) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.up = false;
        }
        self.gone.insert(id);
    }

    /// Worker `id` waits for an answer of `other` and checks on it.
    pub fn check_on(&mut self, id: WorkerId, other: WorkerId) {
        let node = self.nodes.get_mut(&id).expect("known worker");
        let out = node.m.check_on(other);
        self.handle(id, out);
    }

    /// Makes worker `id` leave gracefully. It keeps answering probes.
    pub fn leave(&mut self, id: WorkerId) {
        let node = self.nodes.get_mut(&id).expect("known worker");
        let out = node.m.leave();
        self.gone.insert(id);
        self.handle(id, out);
    }

    /// Cuts worker `id` off the network, or reconnects it. Unlike a crash,
    /// the worker keeps running, and a verdict against it counts as false.
    pub fn isolate(&mut self, id: WorkerId, isolated: bool) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.isolated = isolated;
        }
    }

    /// Splits the workers into `sides`: from now on, every message between
    /// two workers on different sides is lost, until [`heal`](Self::heal).
    /// The workers in none of `sides` form one more side. The workers keep
    /// running, so a verdict against a worker on another side counts as
    /// false.
    pub fn partition(&mut self, sides: &[&[WorkerId]]) {
        for node in self.nodes.values_mut() {
            node.side = 0;
        }
        for (k, side) in sides.iter().enumerate() {
            for id in *side {
                if let Some(node) = self.nodes.get_mut(id) {
                    node.side = k as u32 + 1;
                }
            }
        }
    }

    /// Ends every partition.
    pub fn heal(&mut self) {
        for node in self.nodes.values_mut() {
            node.side = 0;
        }
    }

    /// Cuts the path between workers `a` and `b` alone: every message
    /// between them is lost from now on, while both reach the others.
    pub fn cut(&mut self, a: WorkerId, b: WorkerId) {
        self.paths_cut.insert((a.min(b), a.max(b)));
    }

    /// Changes the loss rate from now on.
    pub fn set_loss(&mut self, loss: f64) {
        self.net.loss = loss;
    }

    /// Sets worker `id`'s local health score, as if it had been unwell: up
    /// to `awareness_max - 1`.
    pub fn set_health(&mut self, id: WorkerId, health: u32) {
        let node = self.nodes.get_mut(&id).expect("known worker");
        let max = node.m.config.awareness_max.saturating_sub(1);
        node.m.health = health.min(max);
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

    /// Every suspicion a member began, also one of a member it already
    /// suspected at a lower incarnation.
    pub fn suspicions(&self) -> &[Suspicion] {
        &self.suspicions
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

    /// How long after `since` the last member of `victim`'s cluster, and the
    /// last member of the other clusters, dropped `victim` from its view (by a
    /// death verdict or a departure), from the records. Zero for a group
    /// with no such record.
    pub fn drop_times(&self, victim: WorkerId, since: Duration) -> (Duration, Duration) {
        let cluster = self.cluster(victim);
        let (mut inside, mut across) = (Duration::ZERO, Duration::ZERO);
        for r in &self.records {
            if r.at >= since
                && matches!(r.event, Event::Died(v, _) | Event::Left(v, _) if v == victim)
            {
                let t = r.at - since;
                if self.cluster(r.observer) == cluster {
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
        let seq = s.seq;
        match s.action {
            Action::Tick(id) => {
                let node = self.nodes.get_mut(&id).expect("known worker");
                if !node.up || node.tick_at != Some(s.at) {
                    return;
                }
                // A paused process runs its loop when the pause ends.
                let mut ready = node.paused_until;
                if let Some(slow) = &mut node.slow
                    && let Some(stall) = slow.at(now, now, &mut self.rng)
                    && stall.pause
                {
                    ready = ready.max(stall.end);
                }
                // The driver hands over every message that arrived before
                // the round first.
                let waiting = node
                    .inbox
                    .values()
                    .filter(|(arrival, _)| *arrival <= now)
                    .map(|&(_, handled)| handled)
                    .max();
                if let Some(handled) = waiting {
                    ready = ready.max(handled);
                }
                if ready > now {
                    node.tick_at = Some(ready);
                    self.schedule(ready, Action::Tick(id));
                    return;
                }
                let next = now + node.round;
                node.tick_at = Some(next);
                let out = node.m.tick();
                self.schedule(next, Action::Tick(id));
                self.handle(id, out);
            }
            Action::Deliver { from, to, payload } => {
                let Some(node) = self.nodes.get_mut(&to) else {
                    return;
                };
                node.inbox.remove(&seq);
                if !node.up || !node.started || node.isolated {
                    self.stats.dropped += 1;
                    return;
                }
                let message = match payload {
                    Payload::Message(m) => m,
                    Payload::Bytes(b) => decode(&b).expect("the simulator sends valid bytes"),
                };
                let out = node.m.receive(from, message);
                self.handle(to, out);
            }
        }
    }

    fn schedule(&mut self, at: Duration, action: Action) -> u64 {
        self.seq += 1;
        self.queue.push(Reverse(Scheduled {
            at,
            seq: self.seq,
            action,
        }));
        self.seq
    }

    fn handle(&mut self, id: WorkerId, out: crate::Output) {
        for o in out.messages {
            self.send(id, o);
        }
        for (suspect, incarnation) in out.suspicions {
            self.suspicions.push(Suspicion {
                at: self.now,
                observer: id,
                suspect,
                incarnation,
            });
        }
        for event in out.events {
            match event {
                Event::Suspected(s, _) if self.is_running(s) => {
                    let incarnation = self.nodes[&s].m.incarnation();
                    if self.suspected.insert((s, incarnation)) {
                        self.stats.false_suspicions += 1;
                        *self.stats.false_suspicions_of.entry(s).or_default() += 1;
                        if self.is_slow(s) {
                            self.stats.false_suspicions_of_slow += 1;
                        }
                    }
                }
                Event::Died(s, _) if self.is_running(s) => {
                    self.stats.false_deaths += 1;
                    *self.stats.false_deaths_of.entry(s).or_default() += 1;
                    if self.is_slow(s) {
                        self.stats.false_deaths_of_slow += 1;
                    }
                }
                Event::Joined(_, _) | Event::Updated(_) => continue,
                _ => {}
            }
            self.records.push(Record {
                at: self.now,
                observer: id,
                event,
            });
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
        let side = sender.side;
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
        let cut = self.nodes.get(&to).is_some_and(|n| n.side != side)
            || self.paths_cut.contains(&(from.min(to), from.max(to)));
        let clusters = (self.cluster(from), self.cluster(to));
        let cross = matches!(clusters, (Some(a), Some(b)) if a != b);
        if cross {
            self.stats.cross_cluster_messages += 1;
        }
        if lost || isolated || cut {
            self.stats.dropped += 1;
            return;
        }
        let (min, max) = if cross {
            (self.net.cluster_latency_min, self.net.cluster_latency_max)
        } else {
            (self.net.latency_min, self.net.latency_max)
        };
        let latency = min + max.saturating_sub(min).mul_f64(self.rng.unit());
        let arrival = self.now + latency;
        let at = self.handled_at(to, arrival);
        let seq = self.schedule(at, Action::Deliver { from, to, payload });
        if let Some(node) = self.nodes.get_mut(&to) {
            node.inbox.insert(seq, (arrival, at));
        }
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
        if node.slow.is_none() && handling.is_zero() && node.paused_until <= arrival {
            return arrival;
        }
        let mut at = arrival.max(node.free_at).max(node.paused_until);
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
