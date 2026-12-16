//! A seeded simulation bus over the real lease, register and epoch counter
//! state machines.
//!
//! One seed drives everything: the order of events, every delay, loss and
//! duplicate, partitions, crashes, process pauses and clock rates. There
//! are no threads, sockets or clocks; the bus keeps a queue of events in
//! true time (microseconds) and hands each to a state machine.
//!
//! # Members
//!
//! - **Servers** (`1..=servers`) each run a [`LeaseVoter`], a
//!   [`RegisterReplica`] and an [`EpochReplica`]. The voter keeps its
//!   [`VoterDurable`] across crashes and the register replica everything;
//!   the epoch replica keeps its [`EpochDurable`], or loses it in some
//!   crashes and recovers ([`Recovery`]) when it restarts. Only one server
//!   at a time is without its epoch state.
//! - **Clients** (`101..`) each run a [`LeaseCandidate`], a
//!   [`RegisterClient`] that reads and writes one register, and an
//!   [`EpochClient`] that reads, increments and compares-and-sets one epoch
//!   counter, one operation of each at a time. A client that holds the
//!   lease sends effects to the sink. Its incarnation is its clock's boot.
//! - **The sink** (`0`) is a [`SinkFence`] outside the group.
//!
//! # Faults
//!
//! Messages are lost, duplicated, delayed and so reordered. Partitions cut
//! a group of members off from the rest, in both directions or in one.
//! Members crash and restart; a restart is a new boot of a clock with a new
//! offset and rate, within `±rho` of real time. Members pause: their clock
//! runs on, but they handle nothing until the pause ends. A server loses
//! its epoch and register state in some crashes, and recovers both from
//! the others before it answers. A server's store fails now and then: the
//! replica keeps its state as it was and sends no reply.
//!
//! # Isolation mode
//!
//! With [`Params::isolate`], one server is cut off from everyone for the
//! whole run, and there are no other partitions, crashes or pauses: every
//! register operation must complete, on the majority that the clients
//! still reach.
//!
//! # Liveness mode
//!
//! After the fault phase, the bus picks a core: a majority of the servers,
//! and every client. Crashed core members restart, partitions and pauses
//! end, and the core's links stop losing messages; servers outside the
//! core stay crashed. Some client must then hold the lease within a bound,
//! a tenure that starts after healing must not end unless its holder gives
//! the lease up, and every register operation must complete, or end in a
//! conflict. So must every epoch counter operation. Both hold unless a
//! server of the core is still without its state and too few others are in
//! the core for it to recover.
//!
//! # Checks
//!
//! In true time, which no member reads: no two tenures overlap, tokens grow
//! from tenure to tenure, every effect is sent inside its sender's tenure,
//! and the sink never takes a token older than one it took. The register's
//! history must be linearizable ([`crate::linearizable`]), and the epoch
//! counter's history must keep the counter's laws
//! ([`check_epochs`](crate::linearizable::check_epochs)); a recovered epoch
//! replica must hold every epoch completed before its recovery started.
//! The epoch counter and the register draw their choices, faults and
//! delays from generators of their own, seeded from the same seed, so that
//! a change to one leaves the others' runs as they were. A run can keep
//! its event log, so that two runs of one seed can be compared byte for
//! byte.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::epoch::{
    Epoch, EpochClient, EpochDurable, EpochOp, EpochOutcome, EpochReplica, EpochReply,
    EpochRequest, Recovery,
};
use noxerve_replication::lease::{
    BootId, Instant, LeaseCandidate, LeaseConfig, LeaseEvent, LeaseReply, LeaseRequest, LeaseVoter,
    Output, PeerMessage, SinkFence, StopReason, VoterDurable,
};
use noxerve_replication::register::{
    self, Config as RegisterConfig, Operation, Outcome, RegisterClient, RegisterReplica, Reply,
    Request, Tag,
};

use crate::linearizable::{self, CasResult, EpochCall, Op, RegisterOp};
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
    /// Register stores that fail, per mille of the requests that change a
    /// replica.
    pub store_fails: u64,
    /// Cut server 1 off for the whole run, with no other partition, crash
    /// or pause, and require every register operation to complete.
    pub isolate: bool,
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
        store_fails: 20,
        isolate: false,
        mutant: Mutant::None,
    };

    /// Isolation: 3 servers, 3 clients, server 1 cut off for 20 s, with
    /// loss, duplication, delays and failing stores, and nothing else.
    pub const ISOLATED: Params = Params {
        settle: 0,
        crash_every: u64::MAX / 4,
        partition_every: u64::MAX / 4,
        pause_every: u64::MAX / 4,
        isolate: true,
        ..Params::DEFAULT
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
    Epoch(EpochRequest),
    EpochReply(EpochReply),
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
    EpochWake(WorkerId),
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
    /// The last register value it saw: what its compare-and-sets expect.
    last: Option<u64>,
    /// When the holder acts next.
    next_act: u64,
    epoch: EpochClient,
    /// The epoch operation in flight, its index in the epoch history, and
    /// when it was last sent.
    epoch_op: Option<(EpochOp, usize, u64)>,
    /// When to start the next epoch operation.
    epoch_next: u64,
    /// The largest epoch it saw: what its compare-and-sets expect.
    epoch_seen: Epoch,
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
    /// A server's replica: all of it is stored, unless the server loses
    /// its state.
    replica: RegisterReplica<u64>,
    /// The server lost its register state, and its recovery while it runs.
    register_lost: bool,
    register_recovery: Option<register::Recovery<u64>>,
    /// A client's state while it is up.
    client: Option<Client>,
    /// A server's epoch replica, and what it stored.
    epoch: EpochReplica,
    epoch_durable: EpochDurable,
    /// The server lost its epoch state, and has not recovered yet.
    lost: bool,
    /// Its recovery while it runs, and the largest epoch completed when it
    /// started.
    recovery: Option<(Recovery, Epoch)>,
    /// The pending epoch wake-up, if any.
    epoch_wake: Option<u64>,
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
    /// Epoch counter operations completed, and in the history.
    pub epochs: (usize, usize),
    /// Epoch replicas that lost their state and recovered.
    pub recoveries: u64,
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
    /// The epoch counter's faults and delays.
    erng: Rng,
    /// The register's choices, faults and delays.
    rrng: Rng,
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
    epochs: Vec<EpochCall>,
    /// When each epoch operation started, and whether its client crashed
    /// before it returned.
    epoch_started: Vec<(u64, bool)>,
    /// Whether every epoch operation must complete once healed.
    epoch_live: bool,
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
            erng: Rng::new(seed ^ 0x6570_6f63_6873),
            rrng: Rng::new(seed ^ 0x7265_6769_7374),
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
            epochs: Vec::new(),
            epoch_started: Vec::new(),
            epoch_live: true,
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
                replica: RegisterReplica::new(1),
                register_lost: false,
                register_recovery: None,
                client: None,
                epoch: EpochReplica::default(),
                epoch_durable: EpochDurable::default(),
                lost: false,
                recovery: None,
                epoch_wake: None,
            };
            bus.nodes.insert(id, node);
            bus.start(id, &register);
        }
        if p.isolate {
            bus.partition = Some((vec![1], false));
        } else {
            let t = bus.rng.range(0, 2 * p.crash_every);
            bus.at(t, Ev::Crash);
            let t = bus.rng.range(0, 2 * p.partition_every);
            bus.at(t, Ev::Partition);
            let t = bus.rng.range(0, 2 * p.pause_every);
            bus.at(t, Ev::Pause);
        }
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
        let boot = self.nodes[&id].clock.boot;
        let node = self.nodes.get_mut(&id).unwrap();
        node.up = true;
        if Self::is_client(id) {
            node.client = Some(Client {
                candidate: LeaseCandidate::new(id, config, rank, 1, now),
                register: RegisterClient::new(id, boot, register.clone(), 1),
                op: None,
                next_op: self.now,
                last: None,
                next_act: self.now,
                epoch: EpochClient::new(id, boot, register.clone()),
                epoch_op: None,
                epoch_next: self.now,
                epoch_seen: Epoch::ZERO,
            });
            self.wake(id, self.now);
            self.epoch_wake(id, self.now);
            return;
        }
        if self.now == 0 {
            node.voter = Some(LeaseVoter::new(lease, now));
        } else {
            node.voter = Some(LeaseVoter::recover(lease, node.durable, now));
        }
        if node.register_lost {
            node.replica = RegisterReplica::recovering(boot);
            let (rec, out) = register::Recovery::start(id, boot, register.clone(), 1);
            node.register_recovery = Some(rec);
            self.log(format_args!("{id} recovers its register state"));
            for (to, req) in out {
                self.send(id, to, Msg::Register(req));
            }
            self.epoch_wake(id, self.now + 100_000);
        } else if self.now > 0 {
            let durable = node.replica.durable().clone();
            node.replica = RegisterReplica::from_durable(durable, boot);
        }
        let node = self.nodes.get_mut(&id).unwrap();
        if node.lost {
            node.epoch = EpochReplica::recovering(boot);
            let (rec, out) = Recovery::start(id, boot, register.clone(), 1);
            let floor = self.completed_epoch();
            let node = self.nodes.get_mut(&id).unwrap();
            node.recovery = Some((rec, floor));
            self.log(format_args!("{id} recovers its epoch state"));
            for (to, req) in out {
                self.send(id, to, Msg::Epoch(req));
            }
            self.epoch_wake(id, self.now + 100_000);
        } else {
            node.epoch = EpochReplica::from_durable(node.epoch_durable.clone(), boot);
        }
    }

    /// The largest epoch an increment or a swap completed with so far.
    fn completed_epoch(&self) -> Epoch {
        self.epochs
            .iter()
            .filter_map(|c| match c.ret {
                Some((_, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some(e),
                _ => None,
            })
            .max()
            .unwrap_or(Epoch::ZERO)
    }

    /// Asks for an epoch wake-up of `id` at `t`, unless an earlier one is
    /// pending.
    fn epoch_wake(&mut self, id: WorkerId, t: u64) {
        let jitter = self.erng.range(0, 2_000);
        let node = self.nodes.get_mut(&id).unwrap();
        let t = t.max(self.now) + jitter;
        if node.epoch_wake.is_none_or(|w| t < w) {
            node.epoch_wake = Some(t);
            self.at(t, Ev::EpochWake(id));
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
        let cut = self.cut(from, to);
        let p = self.p;
        let rng = match msg {
            Msg::Epoch(_) | Msg::EpochReply(_) => &mut self.erng,
            Msg::Register(_) | Msg::RegisterReply(_) => &mut self.rrng,
            _ => &mut self.rng,
        };
        if !healthy && (cut || rng.chance(p.loss)) {
            return;
        }
        let copies = if !healthy && rng.chance(p.duplicate) {
            2
        } else {
            1
        };
        let mut delays = [0; 2];
        for d in delays.iter_mut().take(copies) {
            let (lo, hi) = p.delay;
            *d = if rng.chance(p.slow_share) {
                rng.range(lo, p.slow)
            } else {
                rng.range(lo, hi)
            };
        }
        for &delay in &delays[..copies] {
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
                    self.tenures[i].refused = reason == StopReason::Behind;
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
            Ev::EpochWake(id) => {
                let node = self.nodes.get_mut(&id).unwrap();
                if node.epoch_wake != Some(self.now) {
                    return;
                }
                node.epoch_wake = None;
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.epoch_wake(id, t);
                    return;
                }
                self.on_epoch_wake(id);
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
        node.epoch_wake = None;
        node.paused_until = 0;
        node.voter = None;
        node.recovery = None;
        node.register_recovery = None;
        if let Some(c) = node.client.take() {
            // The operations may or may not have taken effect.
            if let Some((_, i, _)) = c.op {
                self.started[i].1 = true;
            }
            if let Some((_, i, _)) = c.epoch_op {
                self.epoch_started[i].1 = true;
            }
        }
        // A server loses its epoch state in some crashes, while no other
        // server is without it.
        let others_lost = self
            .nodes
            .iter()
            .any(|(&o, n)| o != id && (n.lost || n.register_lost));
        if !Self::is_client(id) && !others_lost && self.erng.chance(300) {
            let node = self.nodes.get_mut(&id).unwrap();
            node.lost = true;
            node.epoch_durable = EpochDurable::default();
            node.register_lost = true;
            self.log(format_args!("{id} loses its epoch and register state"));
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
        // A server of the core without its epoch state recovers from
        // `n + 1 − quorum` others of the core.
        let n = self.lease.voters().len();
        let lost = servers
            .iter()
            .filter(|s| self.nodes[s].lost || self.nodes[s].register_lost)
            .count();
        self.epoch_live = lost == 0 || servers.len() - lost > n - quorum;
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
                let fails = self.rrng.chance(self.p.store_fails);
                let node = self.nodes.get_mut(&to).unwrap();
                let before = node.replica.clone();
                let reply = node.replica.handle(from, &[], r);
                // The change must be stored before the reply leaves; when
                // that fails, the replica keeps its state and stays silent.
                if fails && node.replica.durable() != before.durable() {
                    node.replica = before;
                    self.log(format_args!("{to} fails to store"));
                    return;
                }
                self.send(to, from, Msg::RegisterReply(reply));
            }
            Msg::LeaseReply(r) => {
                let Some(c) = self.client(to) else { return };
                let out = c.candidate.handle(from, r, now);
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::Peer(m) => {
                let Some(c) = self.client(to) else { return };
                let out = c.candidate.handle_peer(from, m, now);
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::RegisterReply(r) if !Self::is_client(to) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let Some(rec) = node.register_recovery.as_mut() else {
                    return;
                };
                rec.handle(from, r);
                let Some(found) = rec.done().cloned() else {
                    return;
                };
                node.replica.recover(&found);
                node.register_recovery = None;
                node.register_lost = false;
                self.report.recoveries += 1;
                self.log(format_args!("{to} recovered its register state"));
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
                    let seen = match (&outcome, &mut self.history[i].op) {
                        (Outcome::Read { value, .. }, RegisterOp::Read(r)) => {
                            *r = *value;
                            Some(*value)
                        }
                        (Outcome::Written { .. }, RegisterOp::Write(v)) => Some(Some(*v)),
                        (Outcome::Swapped { .. }, RegisterOp::Cas { new, result, .. }) => {
                            *result = CasResult::Swapped;
                            Some(Some(*new))
                        }
                        (Outcome::Mismatch { value, .. }, RegisterOp::Cas { result, .. }) => {
                            *result = CasResult::Found(*value);
                            Some(*value)
                        }
                        _ => None,
                    };
                    match seen {
                        Some(seen) => {
                            let ret = self.step();
                            self.history[i].ret = Some(ret);
                            self.client(to).unwrap().last = seen;
                        }
                        // A conflict: it may or may not have taken effect,
                        // and it is over.
                        None => self.started[i].1 = true,
                    }
                    self.log(format_args!("{to} done {outcome:?}"));
                    let next = self.now + self.rrng.range(1_000, 50_000);
                    let c = self.client(to).unwrap();
                    c.op = None;
                    c.next_op = next;
                    self.wake_client(to);
                }
            }
            Msg::Epoch(r) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let reply = node.epoch.handle(from, r);
                // Stored before the reply leaves.
                if !node.epoch.is_recovering() {
                    node.epoch_durable = node.epoch.durable().clone();
                }
                self.send(to, from, Msg::EpochReply(reply));
            }
            Msg::EpochReply(r) if Self::is_client(to) => self.epoch_reply(from, to, r),
            Msg::EpochReply(r) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let Some((rec, floor)) = node.recovery.as_mut() else {
                    return;
                };
                let floor = *floor;
                rec.handle(from, r);
                let Some(found) = rec.done().cloned() else {
                    return;
                };
                node.epoch.recover(&found);
                node.epoch_durable = node.epoch.durable().clone();
                node.recovery = None;
                node.lost = false;
                self.report.recoveries += 1;
                self.log(format_args!("{to} recovered {:?}", found.epoch));
                if found.epoch < floor {
                    self.errors.push(format!(
                        "{to} recovered {:?}, below {floor:?} completed before",
                        found.epoch
                    ));
                }
            }
            Msg::Effect(..) => {}
        }
    }

    fn epoch_reply(&mut self, from: WorkerId, to: WorkerId, r: EpochReply) {
        let Some(c) = self.client(to) else { return };
        let Some((op, i, _)) = c.epoch_op.as_mut() else {
            return;
        };
        let i = *i;
        let out = op.handle(from, r);
        let outcome = op.outcome();
        for (to2, req) in out {
            self.send(to, to2, Msg::Epoch(req));
        }
        let Some(outcome) = outcome else { return };
        let ret = self.step();
        self.epochs[i].ret = Some((ret, outcome));
        self.log(format_args!("{to} done {outcome:?}"));
        let next = self.now + self.erng.range(1_000, 50_000);
        let c = self.client(to).unwrap();
        c.epoch_op = None;
        c.epoch_next = next;
        if let EpochOutcome::Read(e)
        | EpochOutcome::Incremented(e)
        | EpochOutcome::Swapped(e)
        | EpochOutcome::Mismatch(e) = outcome
        {
            c.epoch_seen = c.epoch_seen.max(e);
        }
        self.epoch_wake(to, next);
    }

    /// An epoch wake-up: a recovering server or a client sends its current
    /// phase again, and a client starts its next operation.
    fn on_epoch_wake(&mut self, id: WorkerId) {
        let real = self.now;
        if !Self::is_client(id) {
            let node = &self.nodes[&id];
            let epoch: Vec<_> = node.recovery.iter().flat_map(|(r, _)| r.resend()).collect();
            let reg: Vec<_> = node
                .register_recovery
                .iter()
                .flat_map(|r| r.resend())
                .collect();
            let again = node.recovery.is_some() || node.register_recovery.is_some();
            for (to, req) in epoch {
                self.send(id, to, Msg::Epoch(req));
            }
            for (to, req) in reg {
                self.send(id, to, Msg::Register(req));
            }
            if again {
                self.epoch_wake(id, real + 100_000);
            }
            return;
        }
        let kind = self.erng.range(0, 2);
        let c = self.client(id).unwrap();
        let mut requests = Vec::new();
        let mut started = None;
        match &mut c.epoch_op {
            Some((op, _, sent)) if real >= *sent + 100_000 => {
                *sent = real;
                requests = op.resend();
            }
            Some(_) => {}
            None if real >= c.epoch_next => {
                let (op, out, expected) = match kind {
                    0 => {
                        let (op, out) = c.epoch.read();
                        (op, out, None)
                    }
                    1 => {
                        let (op, out) = c.epoch.increment();
                        (op, out, None)
                    }
                    _ => {
                        let (op, out) = c.epoch.advance_if(c.epoch_seen);
                        (op, out, Some(c.epoch_seen))
                    }
                };
                requests = out;
                started = Some((op, expected));
            }
            None => {}
        }
        if let Some((op, expected)) = started {
            let call = self.step();
            let i = self.epochs.len();
            self.epochs.push(EpochCall {
                maker: id,
                expected,
                call,
                ret: None,
            });
            self.epoch_started.push((real, false));
            self.log(format_args!("{id} starts epoch {i}"));
            self.client(id).unwrap().epoch_op = Some((op, i, real));
        }
        for (to, req) in requests {
            self.send(id, to, Msg::Epoch(req));
        }
        let next = match &self.client(id).unwrap().epoch_op {
            Some((_, _, sent)) => sent + 100_000,
            None => self.client(id).unwrap().epoch_next,
        };
        self.epoch_wake(id, next);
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
        let kind = self.rrng.next_u64() % 3;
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
                requests = op.tick();
            }
            Some(_) => {}
            None if real >= c.next_op => {
                // Unique across restarts: the operation's index.
                let v = id * 1_000_000 + index;
                let (op, out, kind) = match kind {
                    0 => {
                        let (op, out) = c.register.write(v);
                        (op, out, RegisterOp::Write(v))
                    }
                    1 => {
                        let (op, out) = c.register.read();
                        (op, out, RegisterOp::Read(None))
                    }
                    _ => {
                        let (op, out) = c.register.compare_and_set(c.last, v);
                        let cas = RegisterOp::Cas {
                            expected: c.last,
                            new: v,
                            result: CasResult::Found(None),
                        };
                        (op, out, cas)
                    }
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
        if let Some(t) = self.tag_reused {
            return Err(format!("{t:?} was stored with two values"));
        }
        let end = self.p.faults + self.p.settle;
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
            if let Some(t) = tenures
                .iter()
                .filter(lost)
                .find(|t| t.refused || t.start >= settled)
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
            if late > 0 && self.epoch_live {
                return Err(format!(
                    "liveness: {late} register operations never completed"
                ));
            }
            let late = self
                .epochs
                .iter()
                .zip(&self.epoch_started)
                .filter(|&(o, &(at, crashed))| o.ret.is_none() && !crashed && at + 2_000_000 < end)
                .count();
            if late > 0 && self.epoch_live {
                return Err(format!(
                    "liveness: {late} epoch counter operations never completed"
                ));
            }
        }
        if self.p.isolate {
            let late = self
                .history
                .iter()
                .zip(&self.started)
                .filter(|&(o, &(at, over))| o.ret.is_none() && !over && at + 2_000_000 < end)
                .count();
            if late > 0 {
                return Err(format!(
                    "liveness: {late} register operations never completed with server 1 cut off"
                ));
            }
        }
        let done = self.epochs.iter().filter(|o| o.ret.is_some()).count();
        self.report.epochs = (done, self.epochs.len());
        linearizable::check_epochs(&self.epochs)
            .map_err(|e| format!("the epoch counter's history breaks a law: {e}"))?;
        let done = self.history.iter().filter(|o| o.ret.is_some()).count();
        self.report.ops = (done, self.history.len());
        if !linearizable::check(&self.history) {
            return Err(format!(
                "the register history of {} operations is not linearizable",
                self.history.len()
            ));
        }
        Ok(())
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
