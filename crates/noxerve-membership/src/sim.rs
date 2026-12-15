//! A deterministic simulated network, to test whole clusters in one thread.
//!
//! [`Sim`] holds many [`Membership`] state machines and delivers their
//! messages with a random latency and a random loss rate, in virtual time.
//! Everything random comes from one seed, so a run can be repeated exactly.
//! It counts messages, bytes, and wrong verdicts (a member suspected or
//! declared dead while it is in fact running), which is what the tests and
//! `noxerve-sim` check.

use crate::{Config, Event, Membership, Message, Meta, Outgoing, Rng, Status, decode, encode};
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
    /// The probability that a message is lost, from 0 to 1.
    pub loss: f64,
    /// Whether to encode every message to bytes and decode it on arrival.
    /// Slower, but it tests the wire format and counts bytes.
    pub encode: bool,
}

impl Default for NetConfig {
    /// 1 to 10 ms latency, no loss, messages encoded.
    fn default() -> Self {
        Self {
            latency_min: Duration::from_millis(1),
            latency_max: Duration::from_millis(10),
            loss: 0.0,
            encode: true,
        }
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
        let seed = self.rng.next_u64();
        let m = Membership::new(id, Self::addr(id), Meta::new(), config, seed);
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
            },
        );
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
                    }
                }
                Event::Died(s) if self.is_running(s) => self.stats.false_deaths += 1,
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
        if lost || isolated {
            self.stats.dropped += 1;
            return;
        }
        let span = self.net.latency_max.saturating_sub(self.net.latency_min);
        let latency = self.net.latency_min + span.mul_f64(self.rng.unit());
        self.schedule(self.now + latency, Action::Deliver { from, to, payload });
    }
}
