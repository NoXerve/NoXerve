//! A seeded simulation bus over the real lease and register state machines.
//!
//! One seed drives everything: the order of events, every delay, loss and
//! duplicate, partitions, crashes, process pauses and clock rates. There
//! are no threads, sockets or clocks; the bus keeps a queue of events in
//! true time (microseconds) and hands each to a state machine.
//!
//! # Members
//!
//! - **Servers** (`1..=servers`) each run a [`LeaseVoter`] and a
//!   [`RegisterReplica`]. Both keep their state across crashes: the voter
//!   its [`VoterDurable`], the replica everything.
//! - **Clients** (`101..`) each run a [`LeaseCandidate`] and a
//!   [`RegisterClient`] that reads and writes one register, one operation at
//!   a time. A client that holds the lease sends effects to the sink.
//! - **The sink** (`0`) is a [`SinkFence`] outside the group.
//!
//! # Faults
//!
//! Messages are lost, duplicated, delayed and so reordered. Partitions cut
//! a group of members off from the rest, in both directions or in one.
//! Members crash and restart; a restart is a new boot of a clock with a new
//! offset and rate, within `±rho` of real time. Members pause: their clock
//! runs on, but they handle nothing until the pause ends.
//!
//! # Liveness mode
//!
//! After the fault phase, the bus picks a core: a majority of the servers,
//! and every client. Crashed core members restart, partitions and pauses
//! end, and the core's links stop losing messages; servers outside the
//! core stay crashed. Some client must then hold the lease within a bound,
//! a tenure that starts after healing must not end unless its holder gives
//! the lease up, and every register operation must complete.
//!
//! # Checks
//!
//! In true time, which no member reads: no two tenures overlap, tokens grow
//! from tenure to tenure, every effect is sent inside its sender's tenure,
//! and the sink never takes a token older than one it took. The register's
//! history must be linearizable ([`crate::linearizable`]). A run can keep
//! its event log, so that two runs of one seed can be compared byte for
//! byte.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::lease::{
    BootId, Instant, LeaseCandidate, LeaseConfig, LeaseEvent, LeaseReply, LeaseRequest, LeaseVoter,
    Output, PeerMessage, Refusal, SinkFence, StopReason, VoterDurable,
};
use noxerve_replication::register::{
    Config as RegisterConfig, Operation, Outcome, RegisterClient, RegisterReplica, Reply, Request,
    Tag,
};

use crate::linearizable::{self, Op, RegisterOp};
use crate::{Mutant, answer};

/// SplitMix64: small, fast and the same everywhere.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator for `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next_u64() % (hi - lo + 1)
    }

    /// True with probability `per_mille / 1000`.
    pub fn chance(&mut self, per_mille: u64) -> bool {
        self.next_u64() % 1000 < per_mille
    }
}

/// The parameters of a run. Times are microseconds of true time.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Servers: lease voters and register replicas.
    pub servers: usize,
    /// Clients: lease candidates and register clients.
    pub clients: usize,
    /// Length of the fault phase.
    pub faults: u64,
    /// Length of the liveness phase after it; 0 for none.
    pub settle: u64,
    /// The lease, and the holder's margin.
    pub lease: u64,
    /// The holder's margin.
    pub margin: u64,
    /// Clock-rate error bound, in parts per million.
    pub rho: u64,
    /// Message loss, per mille.
    pub loss: u64,
    /// Message duplication, per mille.
    pub duplicate: u64,
    /// One-way delay range of a message.
    pub delay: (u64, u64),
    /// Share of messages, per mille, delayed up to `slow` instead.
    pub slow_share: u64,
    /// The longest delay.
    pub slow: u64,
    /// Mean time between crashes in the group.
    pub crash_every: u64,
    /// Downtime after a crash.
    pub down: (u64, u64),
    /// Mean time between partitions.
    pub partition_every: u64,
    /// How long a partition lasts.
    pub partition: (u64, u64),
    /// Mean time between process pauses in the group.
    pub pause_every: u64,
    /// How long a pause lasts.
    pub pause: (u64, u64),
    /// After healing, some client must hold the lease within this time.
    pub progress: u64,
    /// A planted bug, or none.
    pub mutant: Mutant,
}

impl Params {
    /// The parameters checked on every change: 3 servers, 3 clients, 20 s of
    /// faults and 10 s to settle, a lease of 1 s.
    pub const DEFAULT: Params = Params {
        servers: 3,
        clients: 3,
        faults: 20_000_000,
        settle: 10_000_000,
        lease: 1_000_000,
        margin: 50_000,
        rho: 20_000,
        loss: 50,
        duplicate: 20,
        delay: (200, 5_000),
        slow_share: 30,
        slow: 400_000,
        crash_every: 2_000_000,
        down: (1_000, 3_000_000),
        partition_every: 3_000_000,
        partition: (100_000, 2_000_000),
        pause_every: 3_000_000,
        pause: (1_000, 1_500_000),
        progress: 5_000_000,
        mutant: Mutant::None,
    };

    /// The parameters of seed `seed` in a sweep: the defaults with 3 or 5
    /// servers and 2 to 4 clients.
    pub fn for_seed(seed: u64) -> Params {
        Params {
            servers: if seed % 3 == 2 { 5 } else { 3 },
            clients: 2 + (seed / 3 % 3) as usize,
            ..Params::DEFAULT
        }
    }
}

/// The sink's id.
pub const SINK: WorkerId = 0;

/// The id of client `i`.
fn client_id(i: usize) -> WorkerId {
    101 + i as WorkerId
}

/// A clock of one boot: `local = offset + (real − start) × rate / 10⁶`.
#[derive(Clone, Copy, Debug)]
struct Clock {
    boot: BootId,
    start: u64,
    offset: u64,
    rate: u64,
}

impl Clock {
    fn local(&self, real: u64) -> Instant {
        let elapsed = u128::from(real - self.start) * u128::from(self.rate) / 1_000_000;
        Instant::new(self.boot, self.offset + elapsed as u64)
    }

    /// The first real time at which the clock reads `at` or more.
    fn real(&self, at: u64) -> u64 {
        let d = u128::from(at.saturating_sub(self.offset)) * 1_000_000;
        self.start + d.div_ceil(u128::from(self.rate)) as u64
    }
}

#[derive(Clone, Debug)]
enum Msg {
    Lease(LeaseRequest),
    LeaseReply(LeaseReply),
    Peer(PeerMessage),
    Register(Request<u64>),
    RegisterReply(Reply<u64>),
    /// An effect of a holder: its token and the effect's id.
    Effect(Stamp, (WorkerId, u64)),
}

#[derive(Clone, Debug)]
enum Ev {
    Deliver {
        from: WorkerId,
        to: WorkerId,
        msg: Msg,
    },
    Wake(WorkerId),
    Crash,
    Restart(WorkerId),
    Partition,
    Unpartition,
    Pause,
    Heal,
}

struct Client {
    candidate: LeaseCandidate,
    register: RegisterClient,
    /// The operation in flight, its index in the history, and when it was
    /// last sent.
    op: Option<(Operation<u64>, usize, u64)>,
    /// When to start the next operation.
    next_op: u64,
    /// When the holder acts next.
    next_act: u64,
}

struct Node {
    clock: Clock,
    up: bool,
    /// Never restarts: a server outside the core after healing.
    gone: bool,
    paused_until: u64,
    /// The pending wake-up, if any.
    wake: Option<u64>,
    /// A server's voter while it is up, and what the voter stored.
    voter: Option<LeaseVoter>,
    durable: VoterDurable,
    /// A server's replica: all of it is stored.
    replica: RegisterReplica<u64>,
    /// A client's state while it is up.
    client: Option<Client>,
}

#[derive(Clone, Copy, Debug)]
struct Tenure {
    holder: WorkerId,
    token: Stamp,
    start: u64,
    clock: Clock,
    deadline: u64,
    /// When the holder stopped, crashed, or the run ended.
    stopped: Option<u64>,
    /// The holder released the lease or handed it over.
    planned: bool,
    /// The holder stopped at once on a voter's refusal, not at its
    /// deadline.
    refused: bool,
    /// What the refusal it stopped on showed, if it was an open finding.
    cause: Option<Cause>,
}

/// What a refusal that stops a holder shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// A voter refused the holder's own older renewal as behind a version
    /// the holder itself sent later.
    OwnRenewal,
    /// A voter reported a newer token: a successor's, or a rival's that
    /// never won.
    Newer(Stamp),
}

impl Tenure {
    fn end(&self) -> u64 {
        let by_deadline = self.clock.real(self.deadline);
        self.stopped.map_or(by_deadline, |s| s.min(by_deadline))
    }
}

/// What a run measured.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Tenures of the lease.
    pub tenures: usize,
    /// Share of the run the lease was held.
    pub held: f64,
    /// Share of the liveness phase, from the first tenure in it, the lease
    /// was held.
    pub held_settled: f64,
    /// Register operations completed, and in the history.
    pub ops: (usize, usize),
    /// Messages sent.
    pub messages: u64,
    /// Crashes.
    pub crashes: u64,
    /// The event log, if kept.
    pub log: Option<String>,
}

/// The bus.
pub struct Bus {
    p: Params,
    rng: Rng,
    now: u64,
    seq: u64,
    /// Logical time of the register history: counts its events.
    steps: u64,
    queue: BTreeMap<(u64, u64), Ev>,
    nodes: BTreeMap<WorkerId, Node>,
    lease: LeaseConfig,
    next_boot: BootId,
    version: u64,
    /// The members on one side of the partition, and whether it is cut in
    /// one direction only (from them to the others).
    partition: Option<(Vec<WorkerId>, bool)>,
    healed: Option<u64>,
    sink: SinkFence<(WorkerId, u64)>,
    sink_newest: Option<Stamp>,
    tenures: Vec<Tenure>,
    open: BTreeMap<WorkerId, usize>,
    acts: Vec<(u64, WorkerId, Stamp)>,
    history: Vec<Op>,
    /// When each operation started, and whether its client crashed before
    /// it returned.
    started: Vec<(u64, bool)>,
    /// The value first stored under each tag, and the first tag stored
    /// with two values.
    tags: BTreeMap<Tag, Option<u64>>,
    tag_reused: Option<Tag>,
    /// What the reply being handled shows, should the holder stop on it.
    cause: Option<Cause>,
    errors: Vec<String>,
    report: Report,
}

impl Bus {
    /// A run of `p` from `seed`, keeping its event log if `log`.
    pub fn new(p: Params, seed: u64, log: bool) -> Self {
        let servers: Vec<WorkerId> = (1..=p.servers as WorkerId).collect();
        let lease = LeaseConfig::new(servers.clone(), p.lease, p.margin)
            .and_then(|c| c.with_step(p.lease / 50).with_renew_every(p.lease / 4))
            .map(|c| c.with_retry(p.lease / 30).with_resend(p.lease / 20))
            .expect("valid lease timing");
        let register = RegisterConfig::majority(servers.clone()).expect("servers");
        let mut bus = Self {
            p,
            rng: Rng::new(seed),
            now: 0,
            seq: 0,
            steps: 0,
            queue: BTreeMap::new(),
            nodes: BTreeMap::new(),
            lease,
            next_boot: 1,
            version: 0,
            partition: None,
            healed: None,
            sink: SinkFence::new(),
            sink_newest: None,
            tenures: Vec::new(),
            open: BTreeMap::new(),
            acts: Vec::new(),
            history: Vec::new(),
            started: Vec::new(),
            tags: BTreeMap::new(),
            tag_reused: None,
            cause: None,
            errors: Vec::new(),
            report: Report {
                log: log.then(String::new),
                ..Report::default()
            },
        };
        let clients = (0..p.clients).map(client_id);
        for id in servers.into_iter().chain(clients) {
            let clock = bus.new_clock();
            let node = Node {
                clock,
                up: true,
                gone: false,
                paused_until: 0,
                wake: None,
                voter: None,
                durable: VoterDurable::default(),
                replica: RegisterReplica::new(),
                client: None,
            };
            bus.nodes.insert(id, node);
            bus.start(id, &register);
        }
        let t = bus.rng.range(0, 2 * p.crash_every);
        bus.at(t, Ev::Crash);
        let t = bus.rng.range(0, 2 * p.partition_every);
        bus.at(t, Ev::Partition);
        let t = bus.rng.range(0, 2 * p.pause_every);
        bus.at(t, Ev::Pause);
        if p.settle > 0 {
            bus.at(p.faults, Ev::Heal);
        }
        bus
    }

    fn log(&mut self, line: std::fmt::Arguments) {
        if let Some(log) = &mut self.report.log {
            let _ = writeln!(log, "{} {line}", self.now);
        }
    }

    fn new_clock(&mut self) -> Clock {
        let boot = self.next_boot;
        self.next_boot += 1;
        Clock {
            boot,
            start: self.now,
            offset: self.rng.range(0, 1 << 40),
            rate: self
                .rng
                .range(1_000_000 - self.p.rho, 1_000_000 + self.p.rho),
        }
    }

    fn at(&mut self, t: u64, ev: Ev) {
        self.seq += 1;
        self.queue.insert((t, self.seq), ev);
    }

    fn step(&mut self) -> u64 {
        self.steps += 1;
        self.steps
    }

    fn local(&self, id: WorkerId) -> Instant {
        self.nodes[&id].clock.local(self.now)
    }

    fn is_client(id: WorkerId) -> bool {
        id > 100
    }

    fn servers(&self) -> Vec<WorkerId> {
        self.lease.voters().to_vec()
    }

    fn members(&self) -> Vec<WorkerId> {
        self.nodes.keys().copied().collect()
    }

    fn pick(&mut self, from: &[WorkerId]) -> WorkerId {
        from[self.rng.next_u64() as usize % from.len()]
    }

    /// Starts a member's process on its current clock.
    fn start(&mut self, id: WorkerId, register: &RegisterConfig) {
        let now = self.local(id);
        let (lease, config) = (self.p.lease, self.lease.clone());
        let rank = (id as usize).saturating_sub(101) as u32;
        let node = self.nodes.get_mut(&id).unwrap();
        node.up = true;
        if Self::is_client(id) {
            node.client = Some(Client {
                candidate: LeaseCandidate::new(id, config, rank, 1, now),
                register: RegisterClient::new(id, register.clone(), 1),
                op: None,
                next_op: self.now,
                next_act: self.now,
            });
            self.wake(id, self.now);
        } else if self.now == 0 {
            node.voter = Some(LeaseVoter::new(lease, now));
        } else {
            node.voter = Some(LeaseVoter::recover(lease, node.durable, now));
        }
    }

    /// Asks for a wake-up of `id` at `t`, unless an earlier one is pending.
    fn wake(&mut self, id: WorkerId, t: u64) {
        let jitter = self.rng.range(0, 2_000);
        let node = self.nodes.get_mut(&id).unwrap();
        let t = t.max(self.now) + jitter;
        if node.wake.is_none_or(|w| t < w) {
            node.wake = Some(t);
            self.at(t, Ev::Wake(id));
        }
    }

    fn cut(&self, from: WorkerId, to: WorkerId) -> bool {
        let Some((side, one_way)) = &self.partition else {
            return false;
        };
        let (a, b) = (side.contains(&from), side.contains(&to));
        if *one_way { a && !b } else { a != b }
    }

    fn send(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        self.report.messages += 1;
        // Once healed, the core's links lose and duplicate nothing; the
        // servers outside it are down.
        let healthy = self.healed.is_some();
        if !healthy && (self.cut(from, to) || self.rng.chance(self.p.loss)) {
            return;
        }
        let copies = if !healthy && self.rng.chance(self.p.duplicate) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let (lo, hi) = self.p.delay;
            let delay = if self.rng.chance(self.p.slow_share) {
                self.rng.range(lo, self.p.slow)
            } else {
                self.rng.range(lo, hi)
            };
            let t = self.now + delay;
            self.at(
                t,
                Ev::Deliver {
                    from,
                    to,
                    msg: msg.clone(),
                },
            );
        }
    }

    fn outputs(&mut self, id: WorkerId, out: Vec<Output>) {
        for o in out {
            match o {
                Output::Request(v, r) => self.send(id, v, Msg::Lease(r)),
                Output::Peer(to, m) => self.send(id, to, Msg::Peer(m)),
                Output::Event(e) => self.event(id, e),
            }
        }
    }

    fn event(&mut self, id: WorkerId, e: LeaseEvent) {
        self.log(format_args!("{id} {e:?}"));
        match e {
            LeaseEvent::Acquired { token, deadline } => {
                if self.open.contains_key(&id) {
                    self.errors.push(format!("{id} acquired while holding"));
                }
                let clock = self.nodes[&id].clock;
                self.open.insert(id, self.tenures.len());
                self.tenures.push(Tenure {
                    holder: id,
                    token,
                    start: self.now,
                    clock,
                    deadline: deadline.at,
                    stopped: None,
                    planned: false,
                    refused: false,
                    cause: None,
                });
            }
            LeaseEvent::Renewed { token, deadline } => {
                if let Some(&i) = self.open.get(&id) {
                    if self.tenures[i].token != token {
                        self.errors.push(format!("{id} renewed another token"));
                    }
                    self.tenures[i].deadline = deadline.at;
                }
            }
            LeaseEvent::Stopped { reason, .. } => {
                if let Some(i) = self.open.remove(&id) {
                    self.tenures[i].stopped = Some(self.now);
                    self.tenures[i].planned = matches!(
                        reason,
                        StopReason::Released | StopReason::HandingOver { .. }
                    );
                    self.tenures[i].refused = reason == StopReason::Superseded;
                    self.tenures[i].cause = self.cause;
                }
            }
            LeaseEvent::HandedOver { .. } => {}
        }
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Deliver { from, to, msg } => {
                let Some(node) = self.nodes.get(&to) else {
                    // The sink: never down, never paused.
                    self.deliver(from, to, msg);
                    return;
                };
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.at(t, Ev::Deliver { from, to, msg });
                    return;
                }
                self.log(format_args!("{from}->{to} {msg:?}"));
                self.deliver(from, to, msg);
            }
            Ev::Wake(id) => {
                let node = self.nodes.get_mut(&id).unwrap();
                if node.wake != Some(self.now) {
                    return;
                }
                node.wake = None;
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.wake(id, t);
                    return;
                }
                self.on_wake(id);
            }
            Ev::Crash => {
                let t = self.now + self.rng.range(1, 2 * self.p.crash_every);
                self.at(t, Ev::Crash);
                if self.healed.is_some() {
                    return;
                }
                let members = self.members();
                let id = self.pick(&members);
                self.crash(id);
                let t = self.now + self.rng.range(self.p.down.0, self.p.down.1);
                self.at(t, Ev::Restart(id));
            }
            Ev::Restart(id) => self.restart(id),
            Ev::Partition => {
                if self.healed.is_some() {
                    return;
                }
                let mut members = self.members();
                members.push(SINK);
                let side: Vec<_> = members
                    .into_iter()
                    .filter(|_| self.rng.chance(400))
                    .collect();
                let one_way = self.rng.chance(300);
                self.log(format_args!("partition {side:?} one-way {one_way}"));
                self.partition = Some((side, one_way));
                let t = self.now + self.rng.range(self.p.partition.0, self.p.partition.1);
                self.at(t, Ev::Unpartition);
            }
            Ev::Unpartition => {
                self.partition = None;
                let t = self.now + self.rng.range(1, 2 * self.p.partition_every);
                self.at(t, Ev::Partition);
            }
            Ev::Pause => {
                if self.healed.is_some() {
                    return;
                }
                let members = self.members();
                let id = self.pick(&members);
                let until = self.now + self.rng.range(self.p.pause.0, self.p.pause.1);
                self.log(format_args!("pause {id} until {until}"));
                let node = self.nodes.get_mut(&id).unwrap();
                node.paused_until = node.paused_until.max(until);
                let t = self.now + self.rng.range(1, 2 * self.p.pause_every);
                self.at(t, Ev::Pause);
            }
            Ev::Heal => self.heal(),
        }
    }

    fn crash(&mut self, id: WorkerId) {
        let node = self.nodes.get_mut(&id).unwrap();
        if !node.up {
            return;
        }
        node.up = false;
        node.wake = None;
        node.paused_until = 0;
        node.voter = None;
        if let Some(c) = node.client.take()
            && let Some((_, i, _)) = c.op
        {
            // The operation may or may not have taken effect.
            self.started[i].1 = true;
        }
        self.report.crashes += 1;
        self.log(format_args!("crash {id}"));
        if let Some(i) = self.open.remove(&id) {
            self.tenures[i].stopped = Some(self.now);
        }
    }

    fn restart(&mut self, id: WorkerId) {
        let node = &self.nodes[&id];
        if node.up || node.gone {
            return;
        }
        let clock = self.new_clock();
        self.nodes.get_mut(&id).unwrap().clock = clock;
        self.log(format_args!("restart {id} boot {}", clock.boot));
        let register = RegisterConfig::majority(self.servers()).expect("servers");
        self.start(id, &register);
    }

    /// Ends the fault phase: a majority of the servers and every client form
    /// the core; the rest stay down.
    fn heal(&mut self) {
        let mut servers = self.servers();
        let quorum = self.lease.quorum();
        let size = self.rng.range(quorum as u64, servers.len() as u64) as usize;
        while servers.len() > size {
            let i = self.rng.next_u64() as usize % servers.len();
            let out = servers.remove(i);
            self.crash(out);
            self.nodes.get_mut(&out).unwrap().gone = true;
        }
        self.log(format_args!("heal, core servers {servers:?}"));
        self.healed = Some(self.now);
        self.partition = None;
        for id in self.members() {
            let node = self.nodes.get_mut(&id).unwrap();
            node.paused_until = 0;
            if !node.up && !node.gone {
                self.restart(id);
            }
        }
    }

    fn deliver(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        if let Msg::Effect(token, id) = msg {
            let accepted = self.sink.accept(token, id).is_ok();
            self.log(format_args!("sink {token:?} {id:?} {accepted}"));
            if accepted {
                if self.sink_newest.is_some_and(|n| token < n) {
                    self.errors
                        .push(format!("the sink took {token:?} after a newer token"));
                }
                self.sink_newest = self.sink_newest.max(Some(token));
            }
            return;
        }
        let now = self.local(to);
        let mutant = self.p.mutant;
        match msg {
            Msg::Lease(r) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let Some(voter) = node.voter.as_mut() else {
                    return;
                };
                let reply = answer(mutant, voter, from, r, now);
                // Stored before the reply leaves.
                node.durable = voter.durable();
                self.send(to, from, Msg::LeaseReply(reply));
            }
            Msg::Register(r) => {
                if let Request::Store { tag, value, .. } = &r {
                    let first = *self.tags.entry(*tag).or_insert(*value);
                    if first != *value && self.tag_reused.is_none() {
                        self.tag_reused = Some(*tag);
                    }
                }
                let reply = self.nodes.get_mut(&to).unwrap().replica.handle(r);
                self.send(to, from, Msg::RegisterReply(reply));
            }
            Msg::LeaseReply(r) => {
                let Some(c) = self.client(to) else { return };
                let cause = match r {
                    // A planted bug sends refusals of its own.
                    _ if mutant != Mutant::None => None,
                    LeaseReply::Refused {
                        refusal: Refusal::Behind { version },
                        ..
                    } if version <= c.candidate.version() => Some(Cause::OwnRenewal),
                    LeaseReply::Refused {
                        refusal: Refusal::Behind { .. },
                        ..
                    } => None,
                    LeaseReply::Refused { highest, .. } => Some(Cause::Newer(highest)),
                    _ => None,
                };
                let out = c.candidate.handle(from, r, now);
                self.cause = cause;
                self.outputs(to, out);
                self.cause = None;
                self.wake_client(to);
            }
            Msg::Peer(m) => {
                let Some(c) = self.client(to) else { return };
                let out = c.candidate.handle_peer(from, m, now);
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::RegisterReply(r) => {
                let Some(c) = self.client(to) else { return };
                let Some((op, i, _)) = c.op.as_mut() else {
                    return;
                };
                let i = *i;
                let out = op.handle(from, r);
                let outcome = op.outcome().cloned();
                for (to2, req) in out {
                    self.send(to, to2, Msg::Register(req));
                }
                if let Some(outcome) = outcome {
                    let ret = self.step();
                    self.history[i].ret = Some(ret);
                    if let (Outcome::Read { value, .. }, RegisterOp::Read(_)) =
                        (&outcome, self.history[i].op)
                    {
                        self.history[i].op = RegisterOp::Read(*value);
                    }
                    self.log(format_args!("{to} done {outcome:?}"));
                    let next = self.now + self.rng.range(1_000, 50_000);
                    let c = self.client(to).unwrap();
                    c.op = None;
                    c.next_op = next;
                    self.wake_client(to);
                }
            }
            Msg::Effect(..) => {}
        }
    }

    fn client(&mut self, id: WorkerId) -> Option<&mut Client> {
        self.nodes.get_mut(&id)?.client.as_mut()
    }

    /// Schedules a client's next wake-up from its timers.
    fn wake_client(&mut self, id: WorkerId) {
        let node = &self.nodes[&id];
        let Some(c) = &node.client else { return };
        let lease = node.clock.real(c.candidate.next_wake().at);
        let register = match &c.op {
            Some((_, _, sent)) => sent + 100_000,
            None => c.next_op,
        };
        let act = if c.candidate.holding(node.clock.local(self.now)).is_some() {
            c.next_act
        } else {
            u64::MAX
        };
        self.wake(id, lease.min(register).min(act));
    }

    fn on_wake(&mut self, id: WorkerId) {
        if !Self::is_client(id) {
            return;
        }
        let now = self.local(id);
        let real = self.now;
        let healed = self.healed.is_some();
        let (version, chance) = (self.version, self.rng.next_u64() % 10_000);
        let pick = client_id((self.rng.next_u64() % self.p.clients as u64) as usize);
        let think = self.rng.range(20_000, 80_000);
        let write = self.rng.chance(500);
        let index = self.history.len() as u64;
        let c = self.client(id).unwrap();
        let mut out = c.candidate.tick(now);
        let mut effect = None;
        if let Some(token) = c.candidate.holding(now)
            && real >= c.next_act
        {
            c.next_act = real + think;
            if !healed && chance < 20 && pick != id {
                out.extend(c.candidate.hand_over(pick, now));
            } else if !healed && chance < 30 {
                out.extend(c.candidate.release(now));
            } else {
                effect = Some(token);
                if chance < 500 {
                    c.candidate.set_version(version + 1);
                }
            }
        } else if chance < 1_000 {
            c.candidate.set_version(version);
        }
        let new_version = c.candidate.version();
        // The register: start an operation, or resend the one in flight.
        let mut requests = Vec::new();
        let mut started = None;
        match &mut c.op {
            Some((op, _, sent)) if real >= *sent + 100_000 => {
                *sent = real;
                requests = op.resend();
            }
            Some(_) => {}
            None if real >= c.next_op => {
                let (op, out, kind) = if write {
                    // Unique across restarts: the operation's index.
                    let v = id * 1_000_000 + index;
                    let (op, out) = c.register.write(v);
                    (op, out, RegisterOp::Write(v))
                } else {
                    let (op, out) = c.register.read();
                    (op, out, RegisterOp::Read(None))
                };
                requests = out;
                started = Some((op, kind));
            }
            None => {}
        }
        if let Some((op, kind)) = started {
            let call = self.step();
            let i = self.history.len();
            self.history.push(Op {
                op: kind,
                call,
                ret: None,
            });
            self.started.push((real, false));
            self.log(format_args!("{id} starts {kind:?}"));
            self.client(id).unwrap().op = Some((op, i, real));
        }
        self.version = self.version.max(new_version);
        for (to, req) in requests {
            self.send(id, to, Msg::Register(req));
        }
        if let Some(token) = effect {
            // Effect ids unique across restarts.
            let eid = (id, self.seq);
            self.acts.push((real, id, token));
            self.send(id, SINK, Msg::Effect(token, eid));
        }
        self.outputs(id, out);
        self.wake_client(id);
    }

    /// Runs to the end and checks. Returns what was measured, or what went
    /// wrong.
    pub fn run(mut self) -> Result<Report, String> {
        self.run_to_end()?;
        Ok(self.report)
    }

    fn run_to_end(&mut self) -> Result<(), String> {
        let end = self.p.faults + self.p.settle;
        while let Some(((t, _), ev)) = self.queue.pop_first() {
            if t > end {
                break;
            }
            self.now = t;
            self.handle(ev);
        }
        self.now = end;
        for &i in self.open.values() {
            self.tenures[i].stopped = Some(end);
        }
        self.check()
    }

    fn check(&mut self) -> Result<(), String> {
        if let Some(e) = self.errors.first() {
            return Err(e.clone());
        }
        let end = self.p.faults + self.p.settle;
        // An open finding, reported only when nothing else fails.
        let mut known = None;
        let mut tenures: Vec<Tenure> = self
            .tenures
            .iter()
            .filter(|t| t.start < t.end())
            .copied()
            .collect();
        tenures.sort_by_key(|t| t.start);
        for pair in tenures.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a.end() > b.start {
                return Err(format!(
                    "overlap: {} held {:?} until {}, {} holds {:?} from {}",
                    a.holder,
                    a.token,
                    a.end(),
                    b.holder,
                    b.token,
                    b.start
                ));
            }
            if a.token >= b.token {
                return Err(format!(
                    "token went from {:?} ({}) to {:?} ({})",
                    a.token, a.holder, b.token, b.holder
                ));
            }
        }
        for &(t, who, token) in &self.acts {
            let inside = self.tenures.iter().any(|x| {
                x.holder == who
                    && x.token == token
                    && x.start <= t
                    && (t < x.end() || x.stopped == Some(t))
            });
            if !inside {
                return Err(format!(
                    "{who} acted under {token:?} at {t}, outside its tenure"
                ));
            }
        }
        let held = |from: u64| -> u64 {
            tenures
                .iter()
                .map(|t| t.end().saturating_sub(t.start.max(from)))
                .sum()
        };
        self.report.tenures = tenures.len();
        self.report.held = held(0) as f64 / end as f64;
        if let Some(healed) = self.healed {
            let first = tenures
                .iter()
                .filter(|t| t.end() > healed)
                .map(|t| t.start.max(healed))
                .next();
            match first {
                Some(first) if first <= healed + self.p.progress => {
                    self.report.held_settled = held(first) as f64 / (end - first) as f64;
                }
                _ => {
                    return Err(format!(
                        "liveness: no holder within {} µs of healing at {healed}",
                        self.p.progress
                    ));
                }
            }
            // A tenure that starts once healed ends only when its holder
            // gives the lease up, or with the run. Voters restarted at
            // healing refuse for a lease period, so a tenure that starts in
            // the first two may still run out, but no voter refuses it.
            let settled = healed + 2 * self.p.lease;
            let lost = |t: &&Tenure| t.start >= healed && !t.planned && t.end() < end;
            let won = |token: Stamp| tenures.iter().any(|x| x.token == token);
            let finding = |t: &Tenure| match t.cause {
                Some(Cause::OwnRenewal) => Some("on a refusal of its own older renewal"),
                Some(Cause::Newer(h)) if !won(h) => Some("on a token from a rival that never won"),
                _ => None,
            };
            if let Some((t, f)) = tenures
                .iter()
                .filter(lost)
                .find_map(|t| Some((t, finding(t)?)))
            {
                known.get_or_insert(format!("known: {} stopped at {} {f}", t.holder, t.end()));
            }
            if let Some(t) = tenures
                .iter()
                .filter(lost)
                .find(|t| (t.refused || t.start >= settled) && finding(t).is_none())
            {
                return Err(format!(
                    "liveness: {} lost the lease {:?} at {} after healing at {healed}",
                    t.holder,
                    t.token,
                    t.end()
                ));
            }
            // Every operation of a live client completes within 2 s.
            let late = self
                .history
                .iter()
                .zip(&self.started)
                .filter(|&(o, &(at, crashed))| o.ret.is_none() && !crashed && at + 2_000_000 < end)
                .count();
            if late > 0 {
                return Err(format!(
                    "liveness: {late} register operations never completed"
                ));
            }
        }
        let done = self.history.iter().filter(|o| o.ret.is_some()).count();
        self.report.ops = (done, self.history.len());
        if !linearizable::check(&self.history) {
            let Some(t) = self.tag_reused else {
                return Err(format!(
                    "the register history of {} operations is not linearizable",
                    self.history.len()
                ));
            };
            known.get_or_insert(format!(
                "known: a restarted writer stored {t:?} again with another value, \
                 and the register history is not linearizable"
            ));
        }
        known.map_or(Ok(()), Err)
    }
}

/// Runs seed `seed` with `p`: the report, or the failure. When it fails
/// and `NOXERVE_SIM_LOG` names a file, the run is repeated with its event
/// log, which is written there.
pub fn run(p: Params, seed: u64) -> Result<Report, String> {
    let result = Bus::new(p, seed, false).run();
    if result.is_err()
        && let Ok(path) = std::env::var("NOXERVE_SIM_LOG")
    {
        let mut bus = Bus::new(p, seed, true);
        let mut log = String::new();
        if let Err(e) = bus.run_to_end() {
            log = e + "\n";
        }
        log.insert_str(0, bus.report.log.as_deref().unwrap_or_default());
        std::fs::write(&path, log).expect("write the event log");
    }
    result
}

/// The seeds to run: `NOXERVE_SIM_SEEDS` as `start..end`, or `default`.
pub fn seeds(default: std::ops::Range<u64>) -> std::ops::Range<u64> {
    let Ok(text) = std::env::var("NOXERVE_SIM_SEEDS") else {
        return default;
    };
    let parse = |s: &str| s.trim().parse::<u64>().ok();
    match text.split_once("..") {
        Some((a, b)) => match (parse(a), parse(b)) {
            (Some(a), Some(b)) if a <= b => a..b,
            _ => panic!("NOXERVE_SIM_SEEDS must be start..end, not {text:?}"),
        },
        None => panic!("NOXERVE_SIM_SEEDS must be start..end, not {text:?}"),
    }
}
