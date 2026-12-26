//! A seeded simulation bus over the real hold, register and epoch counter
//! state machines.
//!
//! One seed drives everything: the order of events, every delay, loss and
//! duplicate, partitions, crashes, process pauses, the pace of every
//! member's rounds and membership's verdicts. There are no threads, sockets
//! or clocks; the bus keeps a queue of events in true time (microseconds)
//! and hands each to a state machine. No member reads true time.
//!
//! # Members
//!
//! - **Servers** (`1..=servers`) each run a [`HoldVoter`], a
//!   [`RegisterReplica`] and an [`EpochReplica`]. The voter keeps its
//!   [`VoterDurable`] across crashes and the register replica everything;
//!   the epoch replica keeps its [`EpochDurable`], or loses it in some
//!   crashes and recovers ([`Recovery`]) when it restarts. Only one server
//!   at a time is without its epoch state.
//! - **Clients** (`101..`) each run a [`HoldCandidate`], a
//!   [`RegisterClient`] that reads and writes one register, and an
//!   [`EpochClient`] that reads, increments and compares-and-sets one epoch
//!   counter, one operation of each at a time. A client that holds the
//!   hold sends effects to the sink. Its incarnation counts its boots.
//! - **The sink** (`0`) is a [`Fence`] outside the group, which pinned the
//!   servers' keys. Every effect carries its holder's certificate. The sink
//!   answers a stale effect with the certificate of the newest epoch it has
//!   taken, which stops a holder that a newer epoch superseded.
//!
//! Voters sign their answers under [`MODEL`](crate::MODEL), and holders
//! gather certificates from them, as in the runtime. A holder hands the
//! hold over now and then to another client's lifetime, which holds the
//! next epoch under the certificate it is sent.
//!
//! # Liars and forgers
//!
//! In some runs the last server lies ([`Params::liar`]): it signs a grant
//! for whoever asks. In others a process outside the hold ([`FORGER`])
//! sends the sink effects under epochs nobody granted, with signatures it
//! cannot make ([`Params::forge`]). Two certificates for one epoch must
//! then convict the liar and no other server; the sink must refuse the
//! second holder of an epoch, convict the liar, and refuse every forged
//! certificate; and once the sink convicts the liar, every client stops
//! counting its answers.
//!
//! # Faults
//!
//! Messages are lost, duplicated, delayed and so reordered. Partitions cut
//! a group of members off from the rest, in both directions or in one.
//! Members crash and restart in a new incarnation. Members pause: they
//! handle nothing until the pause ends. Each client runs its hold rounds
//! at its own pace, which changes at random over a wide range. A server
//! loses its epoch and register state in some crashes, and recovers both
//! from the others before it answers. A server's store fails now and then:
//! the replica keeps its state as it was and sends no reply. The links tell
//! a candidate, after a while, that they found no way to a voter that is
//! down or cut off in either direction; a message lost by chance, they do
//! not report.
//!
//! Membership's verdicts come from an oracle. A voter learns a client's
//! current incarnation from each message the client sends it, as from the
//! link's handshake, and that a crashed client is dead some time after the
//! crash. During the fault phase the oracle is also wrong: it tells a voter
//! that a live client is dead (and takes it back later), and tells a client
//! that it is suspected.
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
//! core stay crashed. Every voter of the core learns the truth about every
//! client, the oracle is right from then on, and the clients' paces stay
//! within a factor of two of each other. Some client must then hold the
//! hold within a bound, a tenure that starts after healing must not end
//! unless its holder gives the hold up, and every register operation must
//! complete, or end in a conflict. So must every epoch counter operation.
//! Both hold unless a server of the core is still without its state and
//! too few others are in the core for it to recover.
//!
//! # Checks
//!
//! Unless a server lies, each epoch is acquired by one client at most, and
//! a tenure's epoch is newer than that of every tenure acquired before its
//! holder started the attempt. Every certificate acquired or handed over
//! is valid for its epoch and holder; every effect is sent inside its
//! sender's tenure; and the sink never takes a token older than one it
//! took, takes one holder per epoch, and takes only epochs a holder
//! acquired. How long tenures overlap in
//! true time (a holder that has not yet learned of a newer epoch) is
//! measured and reported, never checked: the sink's fence is what stops
//! that holder's effects. The register's
//! history must be linearizable ([`crate::linearizable`]), and the epoch
//! counter's history must keep the counter's laws
//! ([`check_epochs`](crate::linearizable::check_epochs)); no ballot of the
//! epoch counter is stored with two epochs; a recovered epoch
//! replica must hold every epoch completed before its recovery started; and
//! contention between epoch rounds must end: no operation starts more than
//! [`EPOCH_BIDS`] rounds of its own. Unasked, a holder hands the hold over
//! only to a client that ranks before it.
//! The epoch counter and the register draw their choices, faults and
//! delays from generators of their own, and so does the choice of the
//! servers that lose their state in a crash, all seeded from the same seed,
//! so that a change to one leaves the others' runs as they were. A run can keep
//! its event log, so that two runs of one seed can be compared byte for
//! byte.

mod links;
mod waiting;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::epoch::{
    Epoch, EpochClient, EpochDurable, EpochOp, EpochOutcome, EpochReplica, EpochReply,
    EpochRequest, Recovery,
};
use noxerve_replication::hold::{
    Certificate, Faults, Fence, FenceRefusal, HoldCandidate, HoldConfig, HoldEvent, HoldRequest,
    HoldVoter, Holder, Instance, Output, PeerMessage, Proof, RoundId, SignedReply, SinkFence,
    SinkRefusal, StopReason, Verdict, VoteSeal, VoterDurable, VoterKey, VoterSet, Wish, next_token,
};
use noxerve_replication::register::{
    self, Config as RegisterConfig, Operation, Outcome, RegisterClient, RegisterReplica, Reply,
    Request, Tag,
};

use crate::linearizable::{self, CasResult, EpochCall, Op, RegisterOp};
use crate::{MODEL, ModelKey, Mutant, TRUSTING, answer, lie};
use noxerve_replication::links::Links;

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
    /// Servers: hold voters and register replicas.
    pub servers: usize,
    /// Clients: hold candidates and register clients.
    pub clients: usize,
    /// Length of the fault phase.
    pub faults: u64,
    /// Length of the liveness phase after it; 0 for none.
    pub settle: u64,
    /// The time between a client's hold rounds during the fault phase:
    /// each client's pace changes at random within this range.
    pub pace: (u64, u64),
    /// The time between a client's hold rounds once healed.
    pub pace_settled: (u64, u64),
    /// Mean time between changes of some client's pace.
    pub pace_every: u64,
    /// Mean time between wrong verdicts during the fault phase.
    pub verdict_every: u64,
    /// How long membership takes to declare a crashed member dead, or to
    /// take back a wrong verdict.
    pub detect: (u64, u64),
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
    /// After healing, some client must have the hold within this time.
    pub progress: u64,
    /// The last server lies: it signs a grant for whoever asks.
    pub liar: bool,
    /// Mean time between forged effects at the sink; 0 for none.
    pub forge_every: u64,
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
    /// faults and 10 s to settle; hold rounds every 5 to 200 ms during the
    /// faults, every 40 to 80 ms once healed.
    pub const DEFAULT: Params = Params {
        servers: 3,
        clients: 3,
        faults: 20_000_000,
        settle: 10_000_000,
        pace: (5_000, 200_000),
        pace_settled: (40_000, 80_000),
        pace_every: 1_000_000,
        verdict_every: 1_500_000,
        detect: (100_000, 1_500_000),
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
        liar: false,
        forge_every: 0,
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

/// The most rounds one epoch counter operation may start before the bus
/// takes its contention for one that does not end. Claims keep it under 20
/// across thousands of seeds, faults included; rounds that never yield pass
/// each other hundreds of times.
pub const EPOCH_BIDS: u64 = 64;

/// The sink's id.
pub const SINK: WorkerId = 0;

/// The process outside the hold that forges certificates.
pub const FORGER: WorkerId = 66;

/// The sink: a fence that checks certificates, or under
/// [`Mutant::PlainSink`] one that checks tokens alone.
enum Sink {
    Fence(Fence<(WorkerId, u64)>),
    Plain(SinkFence<(WorkerId, u64)>),
}

/// The id of client `i`.
fn client_id(i: usize) -> WorkerId {
    101 + i as WorkerId
}

#[derive(Clone, Debug)]
enum Msg {
    Hold(HoldRequest),
    HoldReply(SignedReply),
    /// A candidate's pre-votes of this round and older ones wait no more.
    Withdraw(RoundId),
    Peer(PeerMessage),
    Register(Request<u64>),
    RegisterReply(Box<Reply<u64>>),
    Epoch(EpochRequest),
    EpochReply(EpochReply),
    /// An effect of a holder: its certificate and the effect's id.
    Effect(Certificate, (WorkerId, u64)),
    /// The sink refused an effect: the newest token it has taken, with its
    /// certificate if the sink checks them.
    Fenced(Stamp, Option<Certificate>),
}

#[derive(Clone, Debug)]
enum Ev {
    Deliver {
        from: WorkerId,
        to: WorkerId,
        msg: Box<Msg>,
        /// The link of a hold message.
        link: Option<u64>,
    },
    /// The links of a client found no way to a voter for a request of this
    /// round.
    NoWay(WorkerId, WorkerId, RoundId),
    /// A client's link to a voter closed.
    LinkClosed(WorkerId, WorkerId),
    /// The same link, with this id, closed at the voter's end.
    VoterLinkClosed(WorkerId, WorkerId, u64),
    Wake(WorkerId),
    /// A client's next hold round.
    Round(WorkerId),
    EpochWake(WorkerId),
    /// Membership's verdict on a client's lifetime `boot` reaches a server.
    Verdict {
        server: WorkerId,
        client: WorkerId,
        boot: u64,
        verdict: Verdict,
    },
    /// The oracle is wrong once.
    WrongVerdict,
    /// A client's pace changes.
    Pace,
    Crash,
    Restart(WorkerId),
    Partition,
    Unpartition,
    Pause,
    Heal,
    /// The forger sends the sink an effect.
    Forge,
}

struct Client {
    candidate: HoldCandidate,
    /// An attempt is under way, when it started, and the newest epoch
    /// acquired by anyone then.
    attempting: bool,
    asked: u64,
    floor: Option<Stamp>,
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
    /// Its last epoch operation was a read: as a rule, a compare-and-set
    /// from what it returned follows.
    epoch_read: bool,
}

struct Node {
    /// Counts the member's boots: its incarnation.
    boot: u64,
    /// The time between its hold rounds.
    pace: u64,
    /// The pending hold round, if any.
    round: Option<u64>,
    up: bool,
    /// Never restarts: a server outside the core after healing.
    gone: bool,
    paused_until: u64,
    /// The pending wake-up, if any.
    wake: Option<u64>,
    /// A server's voter while it is up, and what the voter stored.
    voter: Option<HoldVoter>,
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
    /// When the holder started the attempt, and when it acquired.
    asked: u64,
    start: u64,
    /// When the holder stopped, crashed, or the run ended.
    stopped: Option<u64>,
    /// Why it stopped; `None` if it crashed or the run ended.
    reason: Option<StopReason>,
    /// The holder's state version was behind the newest written when it
    /// acquired: a quorum that never heard of that write granted it.
    stale: bool,
}

impl Tenure {
    fn end(&self) -> u64 {
        self.stopped.unwrap_or(u64::MAX)
    }

    /// The holder released the hold or handed it over, or stopped as it
    /// must: behind the state, and told so by a voter that saw the write.
    fn planned(&self) -> bool {
        matches!(
            self.reason,
            Some(StopReason::Released | StopReason::HandingOver { .. })
        ) || (self.stale && self.reason == Some(StopReason::Behind))
    }
}

/// What a run measured.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Tenures of the hold.
    pub tenures: usize,
    /// Share of the run in which some client had the hold.
    pub held: f64,
    /// Share of the liveness phase, from the first tenure in it, the hold
    /// was held.
    pub held_settled: f64,
    /// The longest time two holders held at once in true time, each in its
    /// own eyes, and the sum of all such times: a measure, not a check.
    pub overlap: (u64, u64),
    /// Effects the sink refused as older than the newest it took.
    pub fenced: u64,
    /// Handovers that a quorum took, and those whose successor held the
    /// epoch it was handed.
    pub handovers: (u64, u64),
    /// Times the sink convicted the liar.
    pub convictions: u64,
    /// Forged effects the sink refused.
    pub forgeries: u64,
    /// Register operations completed, and in the history.
    pub ops: (usize, usize),
    /// Epoch counter operations completed, and in the history.
    pub epochs: (usize, usize),
    /// The most rounds one epoch counter operation started.
    pub epoch_bids: u64,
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
    /// Which crashes of a server lose its state.
    lrng: Rng,
    now: u64,
    seq: u64,
    /// Logical time of the register history: counts its events.
    steps: u64,
    queue: BTreeMap<(u64, u64), Ev>,
    nodes: BTreeMap<WorkerId, Node>,
    hold: HoldConfig,
    version: u64,
    /// The members on one side of the partition, and whether it is cut in
    /// one direction only (from them to the others).
    partition: Option<(Vec<WorkerId>, bool)>,
    healed: Option<u64>,
    sink: Sink,
    sink_newest: Option<Stamp>,
    /// The holder whose effects the sink took, by epoch.
    sink_took: BTreeMap<Stamp, WorkerId>,
    /// The lying server, if any.
    liar: Option<WorkerId>,
    /// Keys the sink convicted: no client counts their answers.
    evicted: Vec<VoterKey>,
    /// Certificates acquired, and those handed over.
    certificates: Vec<Certificate>,
    handed: Vec<Certificate>,
    /// The client whose holder the bus asked to hand the hold over, while
    /// its outputs are carried out.
    asked_handover: Option<WorkerId>,
    /// When each handover began, by successor and the epoch handed.
    handovers: BTreeMap<(WorkerId, Stamp), u64>,
    /// The newest epoch any client acquired.
    acquired: Option<Stamp>,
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
    /// The epoch first stored under each ballot of the epoch counter.
    ballots: BTreeMap<Epoch, Epoch>,
    /// When each epoch operation started, and whether its client crashed
    /// before it returned.
    epoch_started: Vec<(u64, bool)>,
    /// Whether every epoch operation must complete once healed.
    epoch_live: bool,
    errors: Vec<String>,
    /// The links between clients and voters.
    links: Links,
    /// Whether a run broke the waiting law already.
    waiting_broken: bool,
    /// What each voter said last of a pre-vote to each candidate: its
    /// round and its refusal.
    said: BTreeMap<(WorkerId, WorkerId), (RoundId, Option<noxerve_replication::hold::Refusal>)>,
    report: Report,
}

impl Bus {
    /// A run of `p` from `seed`, keeping its event log if `log`.
    pub fn new(p: Params, seed: u64, log: bool) -> Self {
        let servers: Vec<WorkerId> = (1..=p.servers as WorkerId).collect();
        let hold = HoldConfig::new(servers.clone())
            .map(|c| c.with_scheme(MODEL))
            .expect("voters");
        let register = RegisterConfig::majority(servers.clone()).expect("servers");
        let mut bus = Self {
            p,
            rng: Rng::new(seed),
            erng: Rng::new(seed ^ 0x6570_6f63_6873),
            rrng: Rng::new(seed ^ 0x7265_6769_7374),
            lrng: Rng::new(seed ^ 0x6c6f_7373),
            now: 0,
            seq: 0,
            steps: 0,
            queue: BTreeMap::new(),
            nodes: BTreeMap::new(),
            hold,
            version: 0,
            partition: None,
            healed: None,
            sink: {
                let keys = VoterSet::new(
                    Instance::default(),
                    servers.iter().map(|&s| ModelKey(s).public()),
                );
                match p.mutant {
                    Mutant::PlainSink => Sink::Plain(SinkFence::new()),
                    Mutant::TrustingFence => Sink::Fence(Fence::with_scheme(keys, TRUSTING)),
                    _ => Sink::Fence(Fence::with_scheme(keys, MODEL)),
                }
            },
            sink_newest: None,
            sink_took: BTreeMap::new(),
            liar: p.liar.then(|| *servers.last().expect("servers")),
            evicted: Vec::new(),
            certificates: Vec::new(),
            handed: Vec::new(),
            asked_handover: None,
            handovers: BTreeMap::new(),
            acquired: None,
            tenures: Vec::new(),
            open: BTreeMap::new(),
            acts: Vec::new(),
            history: Vec::new(),
            started: Vec::new(),
            tags: BTreeMap::new(),
            tag_reused: None,
            epochs: Vec::new(),
            ballots: BTreeMap::new(),
            epoch_started: Vec::new(),
            epoch_live: true,
            errors: Vec::new(),
            links: Links::default(),
            waiting_broken: false,
            said: BTreeMap::new(),
            report: Report {
                log: log.then(String::new),
                ..Report::default()
            },
        };
        let clients = (0..p.clients).map(client_id);
        for id in servers.into_iter().chain(clients) {
            let pace = bus.rng.range(p.pace.0, p.pace.1);
            let node = Node {
                boot: 1,
                pace,
                round: None,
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
        let t = bus.rng.range(0, 2 * p.pace_every);
        bus.at(t, Ev::Pace);
        let t = bus.rng.range(0, 2 * p.verdict_every);
        bus.at(t, Ev::WrongVerdict);
        if p.settle > 0 {
            bus.at(p.faults, Ev::Heal);
        }
        if p.forge_every > 0 {
            let t = bus.rng.range(0, 2 * p.forge_every);
            bus.at(t, Ev::Forge);
        }
        bus
    }

    fn log(&mut self, line: std::fmt::Arguments) {
        if let Some(log) = &mut self.report.log {
            let _ = writeln!(log, "{} {line}", self.now);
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

    fn is_client(id: WorkerId) -> bool {
        id > 100
    }

    fn servers(&self) -> Vec<WorkerId> {
        self.hold.voters().to_vec()
    }

    fn members(&self) -> Vec<WorkerId> {
        self.nodes.keys().copied().collect()
    }

    fn pick(&mut self, from: &[WorkerId]) -> WorkerId {
        from[self.rng.next_u64() as usize % from.len()]
    }

    /// Starts a member's process in its current incarnation.
    fn start(&mut self, id: WorkerId, register: &RegisterConfig) {
        let config = self.hold.clone();
        let rank = (id as usize).saturating_sub(101) as u32;
        let boot = self.nodes[&id].boot;
        let node = self.nodes.get_mut(&id).unwrap();
        node.up = true;
        if Self::is_client(id) {
            let mut candidate = HoldCandidate::new(id, boot, config, rank);
            for &key in &self.evicted {
                candidate.evict(key);
            }
            let node = self.nodes.get_mut(&id).unwrap();
            node.client = Some(Client {
                candidate,
                attempting: false,
                asked: 0,
                floor: None,
                register: RegisterClient::new(id, boot, register.clone(), 1),
                op: None,
                next_op: self.now,
                last: None,
                next_act: self.now,
                epoch: EpochClient::new(id, boot, register.clone()),
                epoch_op: None,
                epoch_next: self.now,
                epoch_seen: Epoch::ZERO,
                epoch_read: false,
            });
            self.wake(id, self.now);
            self.next_round(id);
            self.epoch_wake(id, self.now);
            return;
        }
        node.voter = Some(HoldVoter::from_durable(node.durable.clone()));
        // Membership tells the restarted server which clients are dead.
        let down: Vec<_> = self
            .nodes
            .iter()
            .filter(|&(&c, n)| Self::is_client(c) && !n.up)
            .map(|(&c, n)| (c, n.boot))
            .collect();
        for (client, boot) in down {
            let t = self.now + self.rng.range(self.p.detect.0, self.p.detect.1);
            self.at(
                t,
                Ev::Verdict {
                    server: id,
                    client,
                    boot,
                    verdict: Verdict::Dead,
                },
            );
        }
        let node = self.nodes.get_mut(&id).unwrap();
        if node.register_lost {
            node.replica = RegisterReplica::learned(id, register.replicas(), &[], true, boot);
            let (rec, out) = register::Recovery::start(id, &node.replica, register.replicas(), 1);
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

    /// Schedules a client's next hold round, one pace from now.
    fn next_round(&mut self, id: WorkerId) {
        let node = self.nodes.get_mut(&id).unwrap();
        let t = self.now + node.pace;
        node.round = Some(t);
        self.at(t, Ev::Round(id));
    }

    /// A client's hold round: membership's heartbeat, and the word to go
    /// on.
    fn on_round(&mut self, id: WorkerId) {
        let Some(c) = self.client(id) else { return };
        // Every client's program wants the hold, also after it handed it
        // over, as a program says at each step.
        c.candidate.set_wish(Wish::Hold);
        let mut out = c.candidate.heartbeat();
        out.extend(c.candidate.resume());
        self.outputs(id, out);
        self.next_round(id);
        self.wake_client(id);
    }

    fn outputs(&mut self, id: WorkerId, out: Vec<Output>) {
        for o in out {
            match o {
                Output::Request(v, r) => self.send(id, v, Msg::Hold(r)),
                Output::Peer(to, m) => self.send(id, to, Msg::Peer(m)),
                Output::Withdraw(v, round) => self.send(id, v, Msg::Withdraw(round)),
                Output::Event(e) => self.event(id, e),
            }
        }
        let (acquired, now) = (self.acquired, self.now);
        let Some(c) = self.client(id) else { return };
        let attempting = c.candidate.is_attempting();
        if attempting && !c.attempting {
            c.floor = acquired;
            c.asked = now;
        }
        c.attempting = attempting;
    }

    fn event(&mut self, id: WorkerId, e: HoldEvent) {
        self.log(format_args!("{id} {e:?}"));
        match e {
            HoldEvent::Acquired { token, certificate } => {
                if self.open.contains_key(&id) {
                    self.errors.push(format!("{id} acquired while holding"));
                }
                self.certified(&certificate, token, id, "acquired");
                if self.handed.contains(&certificate) {
                    self.report.handovers.1 += 1;
                }
                if let Some(t) = self.tenures.iter().find(|t| t.token == token) {
                    if self.liar.is_none() {
                        self.errors.push(format!(
                            "{id} acquired {token:?}, which {} acquired before",
                            t.holder
                        ));
                    }
                    // Two certificates for one epoch: the liar signed both,
                    // and they prove it of nobody else.
                    for other in &self.certificates {
                        if other.token == token && other.holder != certificate.holder {
                            let proofs = Proof::between(&Instance::default(), other, &certificate);
                            if !self.convicts_liar(&proofs) {
                                self.errors.push(format!(
                                    "two certificates for {token:?} convict {proofs:?}, not the liar"
                                ));
                            }
                        }
                    }
                }
                self.certificates.push(certificate);
                let now = self.now;
                let (floor, asked) = self.client(id).map_or((None, now), |c| (c.floor, c.asked));
                // A handed epoch was asked for when its handover began.
                let asked = self
                    .handovers
                    .get(&(id, token))
                    .map_or(asked, |&t| asked.min(t));
                if let Some(floor) = floor.filter(|&f| token <= f)
                    && self.liar.is_none()
                {
                    self.errors.push(format!(
                        "{id} acquired {token:?}, not newer than {floor:?} acquired before its attempt"
                    ));
                }
                self.acquired = self.acquired.max(Some(token));
                self.open.insert(id, self.tenures.len());
                let newest = self.version;
                let stale = self
                    .client(id)
                    .is_some_and(|c| c.candidate.version() < newest);
                self.tenures.push(Tenure {
                    holder: id,
                    token,
                    asked,
                    start: self.now,
                    stopped: None,
                    reason: None,
                    stale,
                });
            }
            HoldEvent::Confirmed { token } => {
                if let Some(&i) = self.open.get(&id)
                    && self.tenures[i].token != token
                {
                    self.errors.push(format!("{id} confirmed another token"));
                }
            }
            HoldEvent::Stopped { reason, token } => {
                // Unasked, a holder hands the hold over only to a contender
                // that ranks before it and said it is back.
                if let StopReason::HandingOver { successor } = reason
                    && self.asked_handover != Some(id)
                    && successor.worker >= id
                {
                    self.errors.push(format!(
                        "{id} handed {token:?} over to {successor:?}, which ranks after it, unasked"
                    ));
                }
                if let StopReason::HandingOver { successor } = reason {
                    self.handovers
                        .entry((successor.worker, next_token(token)))
                        .or_insert(self.now);
                }
                if let Some(i) = self.open.remove(&id) {
                    self.tenures[i].stopped = Some(self.now);
                    self.tenures[i].reason = Some(reason);
                }
            }
            HoldEvent::Unconfirmed { .. } => {}
            HoldEvent::HandedOver {
                token,
                successor,
                certificate,
            } => {
                self.report.handovers.0 += 1;
                if certificate.holder != successor {
                    self.errors.push(format!(
                        "{id} handed {token:?} over to {successor:?} under {certificate:?}"
                    ));
                }
                self.certified(
                    &certificate,
                    next_token(token),
                    successor.worker,
                    "handed over",
                );
                self.handed.push(certificate);
            }
            HoldEvent::NotHandedOver { .. }
            | HoldEvent::Released { .. }
            | HoldEvent::Refused { .. }
            | HoldEvent::Moving => {}
        }
    }

    /// Checks that `certificate` shows epoch `token` granted to `who`.
    fn certified(&mut self, certificate: &Certificate, token: Stamp, who: WorkerId, what: &str) {
        let voters = self.servers();
        let valid =
            certificate.verify_by_worker(&Instance::default(), &voters, Faults::Crash, MODEL);
        if certificate.token != token || certificate.holder.worker != who || valid.is_err() {
            self.errors.push(format!(
                "{who} {what} {token:?} under {certificate:?}: {valid:?}"
            ));
        }
    }

    /// Whether `proofs` convict the liar, and only the liar.
    fn convicts_liar(&self, proofs: &[Proof]) -> bool {
        !proofs.is_empty()
            && proofs.iter().all(|p| {
                let (voters, faults) = (self.hold.voters(), self.hold.faults());
                let at = Instance::default();
                let certified =
                    |c: &Certificate| c.verify_by_worker(&at, voters, faults, MODEL).is_ok();
                p.verify(MODEL, certified)
                    && self.liar.is_some_and(|l| p.liar() == ModelKey(l).public())
            })
    }

    /// The sink takes effect `id` of `from` under `certificate`, or refuses
    /// it.
    fn sink(&mut self, from: WorkerId, certificate: Certificate, id: (WorkerId, u64)) {
        let token = certificate.token;
        let result = match &mut self.sink {
            Sink::Fence(f) => f.accept(token, &certificate, id),
            Sink::Plain(f) => f.accept(token, id).map_err(|r| match r {
                SinkRefusal::Stale { newest } => FenceRefusal::Stale { newest },
                SinkRefusal::Duplicate => FenceRefusal::Duplicate,
            }),
        };
        self.log(format_args!("sink {token:?} {id:?} {result:?}"));
        match result {
            Ok(()) => {
                if self.sink_newest.is_some_and(|n| token < n) {
                    self.errors
                        .push(format!("the sink took {token:?} after a newer token"));
                }
                self.sink_newest = self.sink_newest.max(Some(token));
                let first = *self.sink_took.entry(token).or_insert(from);
                if first != from {
                    self.errors.push(format!(
                        "the sink took effects of {first} and {from} under {token:?}"
                    ));
                }
                if !self
                    .certificates
                    .iter()
                    .any(|c| c.token == token && c.holder == certificate.holder)
                {
                    self.errors.push(format!(
                        "the sink took {token:?} from {from}, which no holder acquired"
                    ));
                }
            }
            Err(FenceRefusal::Stale { newest }) => {
                self.report.fenced += 1;
                let proof = match &self.sink {
                    Sink::Fence(f) => f.certificate().cloned(),
                    Sink::Plain(_) => None,
                };
                self.send(SINK, from, Msg::Fenced(newest, proof));
            }
            Err(FenceRefusal::Duplicate) => {}
            Err(FenceRefusal::Uncertified(e)) => {
                if from == FORGER {
                    self.report.forgeries += 1;
                } else {
                    self.errors.push(format!(
                        "the sink refused {from}'s certificate for {token:?}: {e}"
                    ));
                }
            }
            Err(FenceRefusal::Equivocation(proofs)) => {
                if !self.convicts_liar(&proofs) {
                    self.errors
                        .push(format!("the sink convicted {proofs:?}, not the liar"));
                    return;
                }
                self.report.convictions += 1;
                // The liar is evicted: no client counts its answers again.
                for p in proofs {
                    let key = p.liar();
                    if self.evicted.contains(&key) {
                        continue;
                    }
                    self.log(format_args!("evict {}", MODEL.owner(&key)));
                    self.evicted.push(key);
                    for id in self.members() {
                        if let Some(c) = self.client(id) {
                            let out = c.candidate.evict(key);
                            self.outputs(id, out);
                            self.wake_client(id);
                        }
                    }
                }
            }
        }
    }

    /// The forger sends the sink an effect under the epoch after the newest
    /// acquired, for itself, with signatures it cannot make.
    fn forge(&mut self) {
        if self.healed.is_some() {
            return;
        }
        let t = self.now + self.rng.range(1, 2 * self.p.forge_every);
        self.at(t, Ev::Forge);
        let certificate = Certificate {
            token: next_token(self.acquired.unwrap_or_default()),
            holder: Holder {
                worker: FORGER,
                incarnation: 1,
            },
            votes: self
                .servers()
                .into_iter()
                .map(|s| VoteSeal {
                    key: ModelKey(s).public(),
                    trust: 0,
                    incarnation: 0,
                    signature: [7; 64],
                })
                .collect(),
            moves: Vec::new(),
        };
        self.seq += 1;
        let id = (FORGER, self.seq);
        self.send(FORGER, SINK, Msg::Effect(certificate, id));
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Deliver {
                from,
                to,
                msg,
                link,
            } => {
                // A hold message on a link that closed since arrives
                // nowhere, and closes nothing more.
                if let Some(id) = link
                    && !self.arrives(id)
                {
                    return;
                }
                let Some(node) = self.nodes.get(&to) else {
                    // The sink: never down, never paused.
                    self.deliver(from, to, *msg, link);
                    return;
                };
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.at(
                        t,
                        Ev::Deliver {
                            from,
                            to,
                            msg,
                            link,
                        },
                    );
                    return;
                }
                self.log(format_args!("{from}->{to} {msg:?}"));
                self.deliver(from, to, *msg, link);
            }
            Ev::NoWay(id, voter, round) => {
                let node = &self.nodes[&id];
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.at(t, Ev::NoWay(id, voter, round));
                    return;
                }
                let Some(c) = self.client(id) else { return };
                let out = c.candidate.unreachable(voter, round);
                self.outputs(id, out);
            }
            Ev::LinkClosed(id, voter) => {
                let node = &self.nodes[&id];
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.at(t, Ev::LinkClosed(id, voter));
                    return;
                }
                let Some(c) = self.client(id) else { return };
                let out = c.candidate.link_closed(voter);
                self.outputs(id, out);
            }
            Ev::VoterLinkClosed(server, client, id) => {
                let node = &self.nodes[&server];
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    self.at(t, Ev::VoterLinkClosed(server, client, id));
                    return;
                }
                if let Some(v) = self.nodes.get_mut(&server).unwrap().voter.as_mut() {
                    v.link_closed(client, id);
                    self.due(server);
                }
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
            Ev::Round(id) => {
                let node = self.nodes.get_mut(&id).unwrap();
                if node.round != Some(self.now) {
                    return;
                }
                node.round = None;
                if !node.up {
                    return;
                }
                if node.paused_until > self.now {
                    let t = node.paused_until;
                    node.round = Some(t);
                    self.at(t, Ev::Round(id));
                    return;
                }
                self.on_round(id);
            }
            Ev::Verdict {
                server,
                client,
                boot,
                verdict,
            } => {
                // Only a verdict on the client's current lifetime, and only
                // a true one: dead while it is down, alive while it is up.
                let c = &self.nodes[&client];
                if c.boot != boot || c.up != (verdict == Verdict::Alive) {
                    return;
                }
                self.log(format_args!(
                    "verdict {client}@{boot} {verdict:?} at {server}"
                ));
                if let Some(v) = self.nodes.get_mut(&server).unwrap().voter.as_mut() {
                    v.verdict_on(client, boot, verdict);
                    self.due(server);
                }
            }
            Ev::WrongVerdict => {
                if self.healed.is_some() {
                    return;
                }
                let t = self.now + self.rng.range(1, 2 * self.p.verdict_every);
                self.at(t, Ev::WrongVerdict);
                let clients: Vec<_> = self
                    .members()
                    .into_iter()
                    .filter(|&c| Self::is_client(c) && self.nodes[&c].up)
                    .collect();
                if clients.is_empty() {
                    return;
                }
                let client = self.pick(&clients);
                if self.rng.chance(500) {
                    // A false accusation, taken back later.
                    let servers = self.servers();
                    let server = self.pick(&servers);
                    let boot = self.nodes[&client].boot;
                    self.log(format_args!("accuse {client}@{boot} at {server}"));
                    if let Some(v) = self.nodes.get_mut(&server).unwrap().voter.as_mut() {
                        v.verdict_on(client, boot, Verdict::Dead);
                        self.due(server);
                    }
                    let t = self.now + self.rng.range(self.p.detect.0, self.p.detect.1);
                    self.at(
                        t,
                        Ev::Verdict {
                            server,
                            client,
                            boot,
                            verdict: Verdict::Alive,
                        },
                    );
                } else if self.nodes[&client].paused_until <= self.now {
                    self.log(format_args!("suspect {client}"));
                    let all = self.servers().into_iter().collect();
                    let c = self.client(client).unwrap();
                    // A client that hears no voter may be told as well that
                    // all of them are out of reach.
                    let mut out = c.candidate.voters_out_of_reach(all);
                    out.extend(c.candidate.voters_out_of_reach(Default::default()));
                    out.extend(c.candidate.suspected());
                    self.outputs(client, out);
                    self.wake_client(client);
                }
            }
            Ev::Pace => {
                if self.healed.is_some() {
                    return;
                }
                let t = self.now + self.rng.range(1, 2 * self.p.pace_every);
                self.at(t, Ev::Pace);
                let members = self.members();
                let id = self.pick(&members);
                let pace = self.rng.range(self.p.pace.0, self.p.pace.1);
                self.log(format_args!("pace {id} {pace}"));
                self.nodes.get_mut(&id).unwrap().pace = pace;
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
                // The links that it cuts close.
                for client in self.members().into_iter().filter(|&c| Self::is_client(c)) {
                    for server in self.servers() {
                        if self.cut(client, server) || self.cut(server, client) {
                            self.close(client, server);
                        }
                    }
                }
                let t = self.now + self.rng.range(self.p.partition.0, self.p.partition.1);
                self.at(t, Ev::Unpartition);
            }
            Ev::Unpartition => {
                self.partition = None;
                self.voters_back(self.servers());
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
            Ev::Heal => {
                self.heal();
                self.voters_back(self.servers());
            }
            Ev::Forge => self.forge(),
        }
    }

    fn crash(&mut self, id: WorkerId) {
        let node = self.nodes.get_mut(&id).unwrap();
        if !node.up {
            return;
        }
        node.up = false;
        node.wake = None;
        node.round = None;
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
        // A server loses its state in some crashes, while no other server
        // is without it. This is the bound that the laws assume, not a gap
        // of the bus: fewer than a quorum of replicas are without their
        // state at once. With three servers a quorum is two, so one at a
        // time; that is also the bus's choice with five.
        let others_lost = self
            .nodes
            .iter()
            .any(|(&o, n)| o != id && (n.lost || n.register_lost));
        // Drawn for every crash, so that the next draws do not depend on it.
        let loses = self.lrng.chance(300);
        if !Self::is_client(id) && !others_lost && loses {
            let node = self.nodes.get_mut(&id).unwrap();
            node.lost = true;
            node.epoch_durable = EpochDurable::default();
            node.register_lost = true;
            self.log(format_args!("{id} loses its epoch and register state"));
        }
        self.report.crashes += 1;
        self.log(format_args!("crash {id}"));
        // Its links close.
        self.close_all(id);
        if let Some(i) = self.open.remove(&id) {
            self.tenures[i].stopped = Some(self.now);
        }
        // Membership declares a crashed client dead, at each server in its
        // own time.
        if Self::is_client(id) {
            let boot = self.nodes[&id].boot;
            for server in self.servers() {
                let t = self.now + self.rng.range(self.p.detect.0, self.p.detect.1);
                self.at(
                    t,
                    Ev::Verdict {
                        server,
                        client: id,
                        boot,
                        verdict: Verdict::Dead,
                    },
                );
            }
        }
    }

    fn restart(&mut self, id: WorkerId) {
        let node = &self.nodes[&id];
        if node.up || node.gone {
            return;
        }
        let pace = match self.healed {
            Some(_) => self.rng.range(self.p.pace_settled.0, self.p.pace_settled.1),
            None => self.rng.range(self.p.pace.0, self.p.pace.1),
        };
        let node = self.nodes.get_mut(&id).unwrap();
        node.boot += 1;
        node.pace = pace;
        let boot = node.boot;
        self.log(format_args!("restart {id} boot {boot}"));
        let register = RegisterConfig::majority(self.servers()).expect("servers");
        self.start(id, &register);
        if !Self::is_client(id) {
            self.voters_back(vec![id]);
        }
    }

    /// The clients' links to `servers` may open again: each client that is
    /// up hears that they are back.
    fn voters_back(&mut self, servers: Vec<WorkerId>) {
        let clients: Vec<WorkerId> = (self.nodes.iter())
            .filter(|&(&c, n)| Self::is_client(c) && n.up && n.paused_until <= self.now)
            .map(|(&c, _)| c)
            .collect();
        for client in clients {
            let Some(c) = self.client(client) else {
                continue;
            };
            let out: Vec<Output> = (servers.iter())
                .flat_map(|&s| c.candidate.voter_back(s))
                .collect();
            self.outputs(client, out);
            self.wake_client(client);
        }
    }

    /// Ends the fault phase: a majority of the servers and every client form
    /// the core; the rest stay down.
    fn heal(&mut self) {
        let mut servers = self.servers();
        let quorum = self.hold.quorum();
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
        let n = self.hold.voters().len();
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
        // Paces within a factor of two, and membership right: every voter of
        // the core knows every client alive, in its current lifetime.
        let lifetimes: Vec<_> = self
            .members()
            .into_iter()
            .filter(|&c| Self::is_client(c))
            .map(|c| (c, self.nodes[&c].boot))
            .collect();
        for id in self.members() {
            let pace = self.rng.range(self.p.pace_settled.0, self.p.pace_settled.1);
            let node = self.nodes.get_mut(&id).unwrap();
            node.pace = pace;
            if let Some(v) = node.voter.as_mut() {
                for &(c, boot) in &lifetimes {
                    v.verdict_on(c, boot, Verdict::Alive);
                    v.lifetime(c, boot);
                }
            }
            self.due(id);
        }
        // The links between clients open again: a waiting client tells each
        // that voters named to it, and that it ranks before, that it is
        // back, as the first `back` may have been lost.
        let clients: Vec<WorkerId> = (self.members().into_iter())
            .filter(|&c| Self::is_client(c) && self.nodes[&c].up)
            .collect();
        for &a in &clients {
            for &b in &clients {
                let rank = |s: &mut Self, c| s.client(c).map(|c| c.candidate.rank());
                let (Some(ra), Some(rb)) = (rank(self, a), rank(self, b)) else {
                    continue;
                };
                if a != b && ra < rb {
                    let out = self.client(a).unwrap().candidate.holder_heard(b);
                    self.outputs(a, out);
                }
            }
        }
    }

    /// Sends what voter `server` answers waiting pre-votes now.
    fn due(&mut self, server: WorkerId) {
        loop {
            let node = self.nodes.get_mut(&server).unwrap();
            let Some((to, reply)) = node.voter.as_mut().and_then(|v| v.due()) else {
                return;
            };
            let link = node.voter.as_ref().and_then(|v| v.link(to));
            let signed =
                SignedReply::sign(reply, to, &Instance::default(), 0, 0, &ModelKey(server));
            self.answer_on(server, to, Msg::HoldReply(signed), link);
        }
    }

    fn deliver(&mut self, from: WorkerId, to: WorkerId, msg: Msg, link: Option<u64>) {
        if let Msg::Effect(certificate, id) = msg {
            self.sink(from, certificate, id);
            return;
        }
        let mutant = self.p.mutant;
        // The link names the sender's lifetime.
        let lifetime = self
            .nodes
            .get(&from)
            .filter(|n| Self::is_client(from) && n.up)
            .map(|n| n.boot);
        match msg {
            Msg::Hold(r) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let Some(voter) = node.voter.as_mut() else {
                    return;
                };
                if let Some(boot) = lifetime {
                    voter.lifetime(from, boot);
                }
                let reply = if self.liar == Some(to) {
                    lie(from, lifetime.unwrap_or_default(), &r)
                } else {
                    // No server here keeps an open tenure, for which a
                    // holder would show its certificate.
                    answer(mutant, voter, from, link.unwrap_or_default(), &r, false)
                };
                // Stored before the reply leaves.
                node.durable = voter.durable();
                let signed =
                    SignedReply::sign(reply, from, &Instance::default(), 0, 0, &ModelKey(to));
                self.answer_on(to, from, Msg::HoldReply(signed), link);
                self.due(to);
            }
            Msg::Withdraw(round) => {
                let node = self.nodes.get_mut(&to).unwrap();
                if let Some(voter) = node.voter.as_mut() {
                    voter.withdraw(from, round);
                    self.due(to);
                }
            }
            Msg::Register(r) => {
                if let Request::Store { tag, value, .. } = &r {
                    let first = *self.tags.entry(*tag).or_insert(*value);
                    if first != *value && self.tag_reused.is_none() {
                        self.tag_reused = Some(*tag);
                    }
                }
                let fails = self.rrng.chance(self.p.store_fails);
                let set = self.servers();
                let node = self.nodes.get_mut(&to).unwrap();
                let before = node.replica.clone();
                let reply = node.replica.handle(from, &set, r);
                // The change must be stored before the reply leaves; when
                // that fails, the replica keeps its state and stays silent.
                if fails && node.replica.durable() != before.durable() {
                    node.replica = before;
                    self.log(format_args!("{to} fails to store"));
                    return;
                }
                // A notice is not answered.
                if let Some(reply) = reply {
                    self.send(to, from, Msg::RegisterReply(Box::new(reply)));
                }
            }
            Msg::HoldReply(r) => {
                let Some(c) = self.client(to) else { return };
                let out = c.candidate.handle(from, r);
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::Peer(m) => {
                let Some(c) = self.client(to) else { return };
                let out = c.candidate.handle_peer(from, m);
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::Fenced(newest, certificate) => {
                let Some(c) = self.client(to) else { return };
                let out = match certificate {
                    Some(certificate) => c.candidate.observe_certified(&certificate),
                    None => c.candidate.observe(newest),
                };
                self.outputs(to, out);
                self.wake_client(to);
            }
            Msg::RegisterReply(r) if !Self::is_client(to) => {
                let node = self.nodes.get_mut(&to).unwrap();
                let Some(rec) = node.register_recovery.as_mut() else {
                    return;
                };
                let out = rec.handle(from, *r);
                let Some(found) = rec.done() else {
                    for (to2, req) in out {
                        self.send(to, to2, Msg::Register(req));
                    }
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
                let out = op.handle(from, *r);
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
                if let EpochRequest::Store { epoch, ballot, .. } = r
                    && *self.ballots.entry(ballot).or_insert(epoch) != epoch
                {
                    self.errors
                        .push(format!("{ballot:?} was stored with two epochs"));
                }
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
        let bids = op.bids();
        for (to2, req) in out {
            self.send(to, to2, Msg::Epoch(req));
        }
        // Contention ends: the operation that contends for longest goes
        // first, and the others wait for it.
        if bids > self.report.epoch_bids {
            self.report.epoch_bids = bids;
            if bids > EPOCH_BIDS {
                self.errors.push(format!(
                    "{to}'s epoch operation {i} bid {bids} times: contention did not end"
                ));
            }
        }
        let Some(outcome) = outcome else { return };
        let ret = self.step();
        self.epochs[i].ret = Some((ret, outcome));
        self.log(format_args!("{to} done {outcome:?}"));
        let next = self.now + self.erng.range(1_000, 50_000);
        let c = self.client(to).unwrap();
        c.epoch_op = None;
        c.epoch_next = next;
        c.epoch_read = matches!(outcome, EpochOutcome::Read(_));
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
        let swaps = self.erng.chance(700);
        let c = self.client(id).unwrap();
        let kind = if c.epoch_read && swaps { 2 } else { kind };
        let mut requests = Vec::new();
        let mut started = None;
        match &mut c.epoch_op {
            Some((op, _, sent)) if real >= *sent + 100_000 => {
                *sent = real;
                requests = op.tick();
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

    /// Schedules a client's next wake-up for its register operation and
    /// its effects.
    fn wake_client(&mut self, id: WorkerId) {
        let node = &self.nodes[&id];
        let Some(c) = &node.client else { return };
        let register = match &c.op {
            Some((_, _, sent)) => sent + 100_000,
            None => c.next_op,
        };
        let act = if c.candidate.holding().is_some() {
            c.next_act
        } else {
            u64::MAX
        };
        self.wake(id, register.min(act));
    }

    fn on_wake(&mut self, id: WorkerId) {
        if !Self::is_client(id) {
            return;
        }
        let real = self.now;
        let healed = self.healed.is_some();
        let (version, chance) = (self.version, self.rng.next_u64() % 10_000);
        let pick = client_id((self.rng.next_u64() % self.p.clients as u64) as usize);
        let successor = Holder {
            worker: pick,
            incarnation: self.nodes[&pick].boot,
        };
        let think = self.rng.range(20_000, 80_000);
        let kind = self.rrng.next_u64() % 3;
        let index = self.history.len() as u64;
        let c = self.client(id).unwrap();
        let mut out = Vec::new();
        let mut effect = None;
        let mut asked = false;
        if let Some(token) = c.candidate.holding()
            && let Some(certificate) = c.candidate.certificate().cloned()
            && real >= c.next_act
        {
            c.next_act = real + think;
            if !healed && chance < 20 && pick != id {
                asked = true;
                out.extend(c.candidate.hand_over(successor));
            } else if !healed && chance < 30 {
                out.extend(c.candidate.release());
            } else {
                effect = Some((token, certificate));
                // Before some effects the program asks whether it still
                // has the hold, as one does before a sink without a fence;
                // the state version may rise while it asks.
                if chance < 3_000 {
                    out.extend(c.candidate.confirm());
                }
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
        if let Some((token, certificate)) = effect {
            // Effect ids unique across restarts.
            let eid = (id, self.seq);
            self.acts.push((real, id, token));
            self.send(id, SINK, Msg::Effect(certificate, eid));
        }
        self.asked_handover = asked.then_some(id);
        self.outputs(id, out);
        self.asked_handover = None;
        self.wake_client(id);
    }

    /// Runs to the end and checks. Returns what was measured, or what went
    /// wrong.
    pub fn run(mut self) -> Result<Report, String> {
        self.run_to_end()?;
        Ok(self.report)
    }

    /// The most events a run takes, past which it ran away: each of the
    /// m members wakes at most once in the shortest pace of a run of d
    /// microseconds, and each wake leads to at most 8 events for each of
    /// the m members: a request, its copy, its delivery, a reply and its
    /// copy and delivery, and a second answer and its delivery. A run
    /// past it has a loop of messages that feed one another, which would
    /// otherwise grow until memory runs out. As no more events than that
    /// are handled, no more than that are queued either.
    fn most_events(&self) -> u64 {
        let m = (self.p.servers + self.p.clients) as u64;
        let d = self.p.faults + self.p.settle;
        let pace = self.p.pace.0.min(self.p.pace_settled.0).max(1);
        m * (d / pace + 1) * m * 8
    }

    fn run_to_end(&mut self) -> Result<(), String> {
        let end = self.p.faults + self.p.settle;
        let most = self.most_events();
        let mut events = 0u64;
        while let Some(((t, _), ev)) = self.queue.pop_first() {
            if t > end {
                break;
            }
            events += 1;
            if events > most || self.queue.len() as u64 > most {
                return Err(format!(
                    "ran away: more than {most} events by {t} µs, {} still queued",
                    self.queue.len()
                ));
            }
            self.now = t;
            self.handle(ev);
            self.check_waiting();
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
        if let Some(law) = self.links.broken() {
            return Err(format!("links: {law}"));
        }
        let end = self.p.faults + self.p.settle;
        let mut tenures: Vec<Tenure> = self
            .tenures
            .iter()
            .filter(|t| t.start < t.end())
            .copied()
            .collect();
        tenures.sort_by_key(|t| t.start);
        // How long holders overlapped in true time: measured, not checked.
        let (mut max, mut total) = (0, 0);
        for (i, a) in tenures.iter().enumerate() {
            for b in &tenures[i + 1..] {
                if b.start >= a.end() {
                    continue;
                }
                let o = a.end().min(b.end()) - b.start;
                max = max.max(o);
                total += o;
            }
        }
        self.report.overlap = (max, total);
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
            // A tenure asked for once healed ends only when its holder gives
            // the hold up, or with the run: no holder is superseded or out
            // of its voters' reach once membership is right. (A
            // grant asked for before may complete after healing under an
            // epoch already superseded, or with a majority that healing
            // left out; its holder stops, and asks again. A handed epoch is
            // asked for when its handover began.)
            if let Some(t) = tenures
                .iter()
                .find(|t| t.asked >= healed && !t.planned() && t.end() < end)
            {
                return Err(format!(
                    "liveness: {} lost the hold {:?} at {} after healing at {healed}: {:?}",
                    t.holder,
                    t.token,
                    t.end(),
                    t.reason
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
