//! A seeded simulation bus of calls with effect keys, over the real
//! register replicas and operations, the real effect records
//! ([`noxerve_replication::effect`]) and the real draws by pedigree
//! ([`noxerve_placement::draw`]).
//!
//! One seed drives every delay, loss, duplicate, crash and restart. There
//! are no threads, sockets or clocks: the bus keeps a queue of events in
//! true time (microseconds), and no member reads it.
//!
//! # Members
//!
//! - **Callers** (`101..`) each make a script of root calls, a few at a
//!   time: `shop.buy(order, amount)`, a function that may repeat. Each
//!   call is a root of the caller's start; the caller's **mark** is its
//!   oldest open root, and travels on every call. A caller chooses the
//!   server for each attempt by two choices over the draws of the root's
//!   request and the attempt's index, and tries up to three attempts.
//! - **Servers** (`1..=servers`) run `shop.buy` and `pay.charge`. To run
//!   `shop.buy`, a server calls `pay.charge(order, amount)`, a `once`
//!   function whose effect key is the order, under the child request that
//!   the parent's request and the arguments give, choosing its server the
//!   same way, up to three attempts. To run `pay.charge`, a server goes
//!   through the order's effect record, as the runtime library does: read
//!   the slot, collect it, take the [`effect::step`], write it by
//!   compare-and-set, run the function once claimed, record the outcome.
//!   The slots are registers kept by every server's [`RegisterReplica`];
//!   the bus folds the 1024 slots of a function onto two registers, so
//!   that records share a slot as they do under load.
//!
//! # Faults
//!
//! A link can break under a call or its reply: the frame may still arrive,
//! late, and the sender learns, later, that the call is unavailable, as
//! when a connection ends. The sender then retries on the next attempt, so
//! copies of one call run side by side and arrive after the call ended.
//! Register frames are lost, duplicated and delayed. Callers and servers
//! crash and restart in a new incarnation; a server keeps its register
//! replicas, loses its calls in progress, and its runs stop. A member
//! learns another's incarnation from each frame it sends, as from a link's
//! hello; a start is over once a later one is heard of. After the fault
//! phase, crashed members restart and links stop breaking: every root call
//! must then end.
//!
//! # Checks
//!
//! - **Once while kept.** An order's `pay.charge` runs again only after
//!   every root that used its earlier run is [`Params::retain`] roots
//!   behind its caller's true mark, or of a start that is over.
//! - **Replays are outcomes.** Every answer of `pay.charge` is the outcome
//!   of a run of its order, or says that the run may or may not have taken
//!   effect.
//! - **Retries repeat their draws.** Every draw for a request and an
//!   attempt index is the same wherever and whenever it is made.
//! - **Progress.** Every root call ends.
//!
//! The same seed always gives the same event log.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use noxerve_placement::WorkerId;
use noxerve_placement::balance::{call_pair, two_choices};
use noxerve_placement::draw::DrawKey;
use noxerve_replication::Incarnation;
use noxerve_replication::effect::{
    self, ArgsHash, Claim, KeyHash, Known, RequestId, Root, Slot, Step,
};
use noxerve_replication::register::{
    Config, Operation, Outcome, Outgoing, RegisterClient, RegisterDurable, RegisterReplica, Reply,
    Request,
};

use crate::bus::Rng;

/// A bug planted in the bus's servers, to show that the checks find it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CallsMutant {
    /// No planted bug.
    #[default]
    None,
    /// `pay.charge` runs without its effect record, as a call layer that
    /// takes it for idempotent.
    NoRecords,
    /// Draws count the server's own choices instead of the attempt's index:
    /// a retried call draws other workers.
    DrawByCount,
}

/// The parameters of a run. Times are microseconds of true time.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Servers.
    pub servers: usize,
    /// Callers.
    pub callers: usize,
    /// Root calls per caller.
    pub calls: usize,
    /// Root calls a caller keeps open at once.
    pub parallel: usize,
    /// Orders: the effect keys, shared by all callers.
    pub orders: u64,
    /// How many roots of its caller a record outlives its own by.
    pub retain: u64,
    /// Chance, per mille, that a link breaks under a call or a reply.
    pub breaks: u64,
    /// Chance, per mille, that a register frame is lost, and that it is
    /// duplicated.
    pub loss: u64,
    /// Chance, per mille, at each fault round, that a member crashes.
    pub crash: u64,
    /// When the faults end.
    pub fault_until: u64,
    /// When every root call must have ended.
    pub end: u64,
    /// The planted bug.
    pub mutant: CallsMutant,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            servers: 3,
            callers: 3,
            calls: 12,
            parallel: 2,
            orders: 6,
            retain: 2,
            breaks: 120,
            loss: 50,
            crash: 60,
            fault_until: 300_000,
            end: 20_000_000,
            mutant: CallsMutant::None,
        }
    }
}

/// What a run saw.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Root calls made, and those that ended in an answer.
    pub roots: u64,
    /// Root calls answered with a charge.
    pub charged: u64,
    /// Runs of `pay.charge`.
    pub runs: u64,
    /// Answers of `pay.charge` replayed from a record.
    pub replays: u64,
    /// Calls refused: the key bound to other arguments, or the root over.
    pub refused: u64,
    /// Runs recorded as having perhaps taken effect.
    pub uncertain: u64,
    /// Attempts after the first, of both functions.
    pub retries: u64,
    /// Draws made again for a request and an attempt already drawn.
    pub redraws: u64,
    /// Crashes.
    pub crashes: u64,
    /// The event log.
    pub log: Vec<String>,
}

/// The two functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Function {
    Buy,
    Charge,
}

impl Function {
    fn name(self) -> &'static str {
        match self {
            Function::Buy => "shop.buy",
            Function::Charge => "pay.charge",
        }
    }
}

/// What a call answers.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    /// The outcome of a run, as recorded.
    Done(Vec<u8>),
    /// Refused: the key holds other arguments, or the root is over.
    Refused,
    /// The link broke, or the callee stopped: may or may not have run.
    Unavailable,
}

#[derive(Clone, Debug)]
enum Body {
    Call {
        call: u64,
        function: Function,
        order: u64,
        amount: u64,
        request: RequestId,
        root: Root,
        mark: u64,
    },
    Reply {
        call: u64,
        answer: Answer,
    },
    Register {
        slot: u64,
        task: u64,
        request: Request<Vec<u8>>,
    },
    Registered {
        task: u64,
        reply: Reply<Vec<u8>>,
    },
}

#[derive(Clone, Debug)]
struct Envelope {
    /// A copy that arrives over a link that broke: it runs, and its
    /// reply goes nowhere.
    orphan: bool,
    from: WorkerId,
    from_inc: Incarnation,
    to: WorkerId,
    to_inc: Incarnation,
    body: Body,
}

#[derive(Clone, Debug)]
enum Event {
    Deliver(Box<Envelope>),
    /// The link under call `call` of `to` broke.
    Broken {
        to: WorkerId,
        inc: Incarnation,
        call: u64,
    },
    /// A server's task takes its next step: a read after a wait, or a
    /// round of its register operation.
    Pace {
        server: WorkerId,
        inc: Incarnation,
        task: u64,
        phase: u64,
    },
    /// A run of `pay.charge` ends.
    Ran {
        server: WorkerId,
        inc: Incarnation,
        task: u64,
    },
    Fault,
    Restart(WorkerId),
    /// A caller starts the root calls it has room for.
    Start(WorkerId, Incarnation),
}

/// The register operation a task waits for, and what it does next.
#[derive(Debug)]
enum Then {
    /// A read for the effect step.
    Step,
    /// A write after which the task steps again, or runs on `true`.
    Write { run: bool },
    /// A read for recording the outcome.
    Record,
    /// A write of the outcome.
    Recorded,
}

#[derive(Debug)]
enum Phase {
    Register {
        op: Box<Operation<Vec<u8>>>,
        then: Then,
    },
    Waiting,
    Running,
}

/// A call a server runs.
#[derive(Debug)]
struct Task {
    from: WorkerId,
    from_inc: Incarnation,
    call: u64,
    function: Function,
    order: u64,
    amount: u64,
    request: RequestId,
    root: Root,
    /// `shop.buy`: the child call's attempt, and its call number.
    attempt: u32,
    child: Option<u64>,
    /// `pay.charge`: the key, the arguments, the claim and the phase.
    key: KeyHash,
    args: ArgsHash,
    slot: u64,
    claim: Claim,
    phase: Phase,
    /// Counts the task's phases: a pace for an earlier phase is dropped.
    phases: u64,
    orphan: bool,
    outcome: Vec<u8>,
}

struct Server {
    inc: Incarnation,
    up: bool,
    replicas: BTreeMap<u64, RegisterReplica<Vec<u8>>>,
    client: RegisterClient,
    known: Known,
    heard: BTreeMap<WorkerId, Incarnation>,
    next_run: u64,
    tasks: BTreeMap<u64, Task>,
    next_task: u64,
    /// Calls this server sent, by number: the task that waits.
    sent: BTreeMap<u64, (u64, WorkerId)>,
    next_call: u64,
    loads: BTreeMap<WorkerId, u64>,
    choices: u64,
}

struct Pending {
    root: Root,
    order: u64,
    amount: u64,
    attempt: u32,
    to: WorkerId,
}

struct Caller {
    inc: Incarnation,
    up: bool,
    next_root: u64,
    /// Root numbers open, by call number.
    open: BTreeMap<u64, Pending>,
    next_call: u64,
    done: usize,
    loads: BTreeMap<WorkerId, u64>,
}

/// The record of an order's last run, as the bus sees it.
struct Run {
    users: BTreeSet<Root>,
    outcome: Option<Vec<u8>>,
}

/// The simulation.
pub struct Bus {
    p: Params,
    rng: Rng,
    now: u64,
    seq: u64,
    queue: BinaryHeap<Reverse<(u64, u64, usize)>>,
    events: BTreeMap<usize, Event>,
    next_event: usize,
    draws: DrawKey,
    servers: Vec<Server>,
    callers: Vec<Caller>,
    runs: BTreeMap<u64, Run>,
    outcomes: BTreeMap<u64, BTreeSet<Vec<u8>>>,
    drawn: BTreeMap<(RequestId, u32), (u64, u64)>,
    report: Report,
    error: Option<String>,
}

const PACE: u64 = 1_000;
const ATTEMPTS: u32 = 3;
const UNCERTAIN: &[u8] = b"may or may not have taken effect";

fn server_id(i: usize) -> WorkerId {
    i as WorkerId + 1
}

fn caller_id(i: usize) -> WorkerId {
    i as WorkerId + 101
}

fn encode_args(order: u64, amount: u64) -> Vec<u8> {
    [order.to_be_bytes(), amount.to_be_bytes()].concat()
}

impl Bus {
    /// A bus for `p`, seeded with `seed`.
    pub fn new(p: Params, seed: u64) -> Self {
        let ids: Vec<WorkerId> = (0..p.servers).map(server_id).collect();
        let config = Config::majority(ids.iter().copied()).expect("servers");
        let servers = ids
            .iter()
            .map(|&id| Server {
                inc: 1,
                up: true,
                replicas: BTreeMap::new(),
                client: RegisterClient::new(id, 1, config.clone(), 1).with_ranking(ids.clone()),
                known: Known::default(),
                heard: BTreeMap::new(),
                next_run: 0,
                tasks: BTreeMap::new(),
                next_task: 0,
                sent: BTreeMap::new(),
                next_call: 0,
                loads: BTreeMap::new(),
                choices: 0,
            })
            .collect();
        let callers = (0..p.callers)
            .map(|_| Caller {
                inc: 1,
                up: true,
                next_root: 0,
                open: BTreeMap::new(),
                next_call: 0,
                done: 0,
                loads: BTreeMap::new(),
            })
            .collect();
        let mut bus = Self {
            p,
            rng: Rng::new(seed),
            now: 0,
            seq: 0,
            queue: BinaryHeap::new(),
            events: BTreeMap::new(),
            next_event: 0,
            draws: DrawKey::derive(&seed.to_be_bytes()),
            servers,
            callers,
            runs: BTreeMap::new(),
            outcomes: BTreeMap::new(),
            drawn: BTreeMap::new(),
            report: Report::default(),
            error: None,
        };
        for c in 0..p.callers {
            bus.at(0, Event::Start(caller_id(c), 1));
        }
        bus.at(PACE, Event::Fault);
        bus
    }

    fn at(&mut self, delay: u64, e: Event) {
        let n = self.next_event;
        self.next_event += 1;
        self.seq += 1;
        self.events.insert(n, e);
        self.queue.push(Reverse((self.now + delay, self.seq, n)));
    }

    fn log(&mut self, line: String) {
        self.report.log.push(format!("{:>9} {line}", self.now));
    }

    fn fail(&mut self, why: String) {
        if self.error.is_none() {
            self.log(format!("FAIL {why}"));
            self.error = Some(why);
        }
    }

    fn faulty(&self) -> bool {
        self.now < self.p.fault_until
    }

    fn server(&mut self, id: WorkerId) -> Option<&mut Server> {
        self.servers
            .get_mut(usize::try_from(id).ok()?.checked_sub(1)?)
    }

    fn caller(&mut self, id: WorkerId) -> Option<&mut Caller> {
        self.callers
            .get_mut(usize::try_from(id).ok()?.checked_sub(101)?)
    }

    fn inc_of(&self, id: WorkerId) -> Option<(Incarnation, bool)> {
        if (1..=self.p.servers as WorkerId).contains(&id) {
            let s = &self.servers[id as usize - 1];
            Some((s.inc, s.up))
        } else {
            let c = self
                .callers
                .get(usize::try_from(id).ok()?.checked_sub(101)?)?;
            Some((c.inc, c.up))
        }
    }

    fn delay(&mut self) -> u64 {
        self.rng.range(50, 2_000)
    }

    /// Sends a call or a reply; under faults its link may break, in which
    /// case it may still arrive, and `breaks` hears of it.
    fn send_call(&mut self, e: Envelope, breaks: Option<(WorkerId, u64)>) {
        let d = self.delay();
        if self.inc_of(e.to).is_none_or(|(i, up)| !up || i != e.to_inc) {
            // No link to a worker that is down: the call is unavailable.
            if let Some((to, call)) = breaks {
                let inc = self.inc_of(to).map_or(0, |(i, _)| i);
                self.at(d, Event::Broken { to, inc, call });
            }
            return;
        }
        if self.faulty() && self.rng.chance(self.p.breaks) {
            if matches!(e.body, Body::Call { .. }) && self.rng.chance(500) {
                let late = self.rng.range(1_000, 40_000);
                let copy = Envelope {
                    orphan: true,
                    ..e.clone()
                };
                self.at(d + late, Event::Deliver(Box::new(copy)));
            }
            let (to, call) = breaks.unwrap_or((e.from, u64::MAX));
            if call != u64::MAX {
                let inc = self.inc_of(to).map_or(0, |(i, _)| i);
                let after = self.rng.range(500, 5_000);
                self.at(d + after, Event::Broken { to, inc, call });
            }
            self.log(format!("break {} -> {}", e.from, e.to));
            return;
        }
        self.at(d, Event::Deliver(Box::new(e)));
    }

    fn send_register(&mut self, e: Envelope) {
        if self.faulty() && self.rng.chance(self.p.loss) {
            return;
        }
        let d = self.delay();
        self.at(d, Event::Deliver(Box::new(e.clone())));
        if self.faulty() && self.rng.chance(self.p.loss) {
            let d = self.delay();
            self.at(d, Event::Deliver(Box::new(e)));
        }
    }

    /// Chooses the server for `attempt` of `request`, by two choices over
    /// the draws of the request and the attempt, and checks that the draws
    /// are those of every earlier choice for the same attempt.
    fn choose(
        &mut self,
        local: Option<WorkerId>,
        loads: &BTreeMap<WorkerId, u64>,
        request: &RequestId,
        attempt: u32,
        count: u64,
    ) -> WorkerId {
        let n = if self.p.mutant == CallsMutant::DrawByCount {
            u32::try_from(count).unwrap_or(u32::MAX)
        } else {
            attempt
        };
        let pair = call_pair(&self.draws, request, n);
        match self.drawn.get(&(*request, attempt)) {
            Some(&earlier) if earlier != pair => {
                self.fail(format!(
                    "attempt {attempt} of request {} drew {pair:?}, after {earlier:?}",
                    hex(request)
                ));
            }
            Some(_) => self.report.redraws += 1,
            None => {
                self.drawn.insert((*request, attempt), pair);
            }
        }
        let members: Vec<WorkerId> = (0..self.p.servers).map(server_id).collect();
        two_choices(
            &members,
            local,
            |m| (loads.get(&m).copied().unwrap_or(0) + 1) as f64,
            pair,
        )
        .expect("servers")
    }

    /// A member hears that `from` runs at `inc`: earlier starts are over.
    fn hear(&mut self, at: WorkerId, from: WorkerId, inc: Incarnation) {
        let Some(s) = self.server(at) else { return };
        let last = s.heard.entry(from).or_insert(inc);
        if inc > *last {
            for i in 0..inc {
                s.known.over.insert((from, i));
            }
            *last = inc;
        }
    }

    /// The true mark of a caller's start: its oldest open root, or its
    /// next one; `None` once the start is over.
    fn true_mark(&self, start: (WorkerId, Incarnation)) -> Option<u64> {
        let c = self
            .callers
            .get(usize::try_from(start.0).ok()?.checked_sub(101)?)?;
        if c.inc != start.1 {
            return None;
        }
        Some(
            c.open
                .values()
                .map(|p| p.root.number)
                .min()
                .unwrap_or(c.next_root),
        )
    }

    fn gone(&self, r: &Root) -> bool {
        self.true_mark(r.start())
            .is_none_or(|m| r.number < m.saturating_sub(self.p.retain))
    }

    /// Runs the bus to its end.
    pub fn run(mut self) -> Result<Report, String> {
        while let Some(Reverse((t, _, n))) = self.queue.pop() {
            if t > self.p.end || self.error.is_some() {
                break;
            }
            self.now = t;
            let e = self.events.remove(&n).expect("event");
            self.handle(e);
            if self.callers.iter().all(|c| c.done == self.p.calls) {
                break;
            }
        }
        if self.error.is_none() {
            let left: Vec<_> = self
                .callers
                .iter()
                .enumerate()
                .filter(|(_, c)| c.done < self.p.calls)
                .map(|(i, c)| (caller_id(i), c.done))
                .collect();
            if !left.is_empty() {
                self.fail(format!("root calls never ended: (caller, done) {left:?}"));
            }
        }
        match self.error {
            Some(e) => Err(format!("{e}\n{}", self.report.log.join("\n"))),
            None => Ok(self.report),
        }
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Deliver(e) => self.deliver(*e),
            Event::Broken { to, inc, call } => self.broken(to, inc, call),
            Event::Pace {
                server,
                inc,
                task,
                phase,
            } => self.pace(server, inc, task, phase),
            Event::Ran { server, inc, task } => self.ran(server, inc, task),
            Event::Fault => self.fault(),
            Event::Restart(id) => self.restart(id),
            Event::Start(id, inc) => self.start_roots(id, inc),
        }
    }

    fn fault(&mut self) {
        if !self.faulty() {
            for i in 0..self.p.servers {
                if !self.servers[i].up {
                    self.restart(server_id(i));
                }
            }
            for i in 0..self.p.callers {
                if !self.callers[i].up {
                    self.restart(caller_id(i));
                }
            }
            return;
        }
        if self.rng.chance(self.p.crash) {
            let n = (self.p.servers + self.p.callers) as u64;
            let i = self.rng.range(0, n - 1) as usize;
            let id = if i < self.p.servers {
                server_id(i)
            } else {
                caller_id(i - self.p.servers)
            };
            // At most one server down at a time, so a majority stays.
            let down = self.servers.iter().filter(|s| !s.up).count();
            if i >= self.p.servers || down == 0 {
                self.crash(id);
            }
        }
        self.at(PACE, Event::Fault);
    }

    fn crash(&mut self, id: WorkerId) {
        if self.inc_of(id).is_none_or(|(_, up)| !up) {
            return;
        }
        self.report.crashes += 1;
        self.log(format!("crash {id}"));
        if let Some(s) = self.server(id) {
            s.up = false;
            s.tasks.clear();
            s.sent.clear();
            s.loads.clear();
        } else if let Some(c) = self.caller(id) {
            c.up = false;
            c.open.clear();
            c.loads.clear();
        }
        // Every link to it ends: open calls to it are unavailable.
        let mut broken = Vec::new();
        for (i, s) in self.servers.iter().enumerate() {
            for (&call, &(_, to)) in &s.sent {
                if to == id {
                    broken.push((server_id(i), s.inc, call));
                }
            }
        }
        for (i, c) in self.callers.iter().enumerate() {
            for (&call, p) in &c.open {
                if p.to == id {
                    broken.push((caller_id(i), c.inc, call));
                }
            }
        }
        for (to, inc, call) in broken {
            let d = self.delay();
            self.at(d, Event::Broken { to, inc, call });
        }
        let back = self.rng.range(2_000, 30_000);
        self.at(back, Event::Restart(id));
    }

    fn restart(&mut self, id: WorkerId) {
        if self.inc_of(id).is_none_or(|(_, up)| up) {
            return;
        }
        let config = Config::majority((0..self.p.servers).map(server_id)).expect("servers");
        let ranking: Vec<WorkerId> = (0..self.p.servers).map(server_id).collect();
        if let Some(s) = self.server(id) {
            s.inc += 1;
            s.up = true;
            let inc = s.inc;
            s.client = RegisterClient::new(id, inc, config, 1).with_ranking(ranking);
            for r in s.replicas.values_mut() {
                *r = RegisterReplica::from_durable(r.durable().clone(), inc);
            }
            s.next_run = 0;
            self.log(format!("restart {id} at {inc}"));
        } else if let Some(c) = self.caller(id) {
            c.inc += 1;
            c.up = true;
            c.next_root = 0;
            let inc = c.inc;
            self.log(format!("restart {id} at {inc}"));
            self.at(0, Event::Start(id, inc));
        }
    }

    // ---- Callers ----

    fn start_roots(&mut self, id: WorkerId, inc: Incarnation) {
        let p = self.p;
        loop {
            let Some(c) = self.caller(id) else { return };
            if !c.up
                || c.inc != inc
                || c.open.len() >= p.parallel
                || c.done + c.open.len() >= p.calls
            {
                return;
            }
            let c = self.caller(id).expect("caller");
            let root = Root {
                worker: id,
                incarnation: inc,
                number: c.next_root,
            };
            c.next_root += 1;
            let call = c.next_call;
            c.next_call += 1;
            let k = (c.done + c.open.len()) as u64;
            // Orders are shared; now and then one comes with other
            // arguments, which its record refuses.
            let order = (id * 7 + k * 5) % p.orders;
            let mut amount = 10 * (order + 1);
            if self.rng.chance(80) {
                amount += 1;
            }
            self.report.roots += 1;
            let c = self.caller(id).expect("caller");
            c.open.insert(
                call,
                Pending {
                    root,
                    order,
                    amount,
                    attempt: 0,
                    to: 0,
                },
            );
            self.log(format!(
                "{id} root {} buys {order} for {amount}",
                root.number
            ));
            self.attempt_root(id, call);
        }
    }

    fn attempt_root(&mut self, id: WorkerId, call: u64) {
        let Some(c) = self.caller(id) else { return };
        let inc = c.inc;
        let loads = c.loads.clone();
        let mark = c
            .open
            .values()
            .map(|p| p.root.number)
            .min()
            .unwrap_or(c.next_root);
        let Some(p) = c.open.get(&call) else { return };
        let (root, order, amount, attempt) = (p.root, p.order, p.amount, p.attempt);
        let request = root.request();
        let to = self.choose(None, &loads, &request, attempt, u64::from(attempt));
        let c = self.caller(id).expect("caller");
        c.open.get_mut(&call).expect("pending").to = to;
        *c.loads.entry(to).or_default() += 1;
        let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
        self.send_call(
            Envelope {
                orphan: false,
                from: id,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Call {
                    call,
                    function: Function::Buy,
                    order,
                    amount,
                    request,
                    root,
                    mark,
                },
            },
            Some((id, call)),
        );
    }

    fn caller_answer(&mut self, id: WorkerId, call: u64, answer: Answer) {
        let Some(c) = self.caller(id) else { return };
        let Some(p) = c.open.get(&call) else { return };
        let to = p.to;
        if let Some(l) = c.loads.get_mut(&to) {
            *l = l.saturating_sub(1);
        }
        if answer == Answer::Unavailable && p.attempt + 1 < ATTEMPTS {
            c.open.get_mut(&call).expect("pending").attempt += 1;
            self.report.retries += 1;
            self.attempt_root(id, call);
            return;
        }
        let p = c.open.remove(&call).expect("pending");
        c.done += 1;
        let inc = c.inc;
        if let Answer::Done(o) = &answer
            && o.as_slice() != UNCERTAIN
        {
            self.report.charged += 1;
        }
        self.log(format!(
            "{id} root {} ends: {}",
            p.root.number,
            describe(&answer)
        ));
        self.at(0, Event::Start(id, inc));
    }

    // ---- Frames ----

    fn deliver(&mut self, e: Envelope) {
        let Some((inc, up)) = self.inc_of(e.to) else {
            return;
        };
        if !up || inc != e.to_inc {
            return;
        }
        if self.inc_of(e.from).is_some_and(|(i, _)| i != e.from_inc)
            && matches!(e.body, Body::Reply { .. })
        {
            // A reply from a start that is over: its link ended with it.
            return;
        }
        self.hear(e.to, e.from, e.from_inc);
        match e.body {
            Body::Call {
                call,
                function,
                order,
                amount,
                request,
                root,
                mark,
            } => {
                let Some(s) = self.server(e.to) else { return };
                let m = s.known.marks.entry(root.start()).or_insert(0);
                *m = (*m).max(mark);
                let from = (e.from, e.from_inc, e.orphan);
                self.task(e.to, from, call, function, order, amount, request, root);
            }
            Body::Reply { call, answer } => {
                if self.caller(e.to).is_some() {
                    self.caller_answer(e.to, call, answer);
                } else {
                    self.server_answer(e.to, call, answer);
                }
            }
            Body::Register {
                slot,
                task,
                request,
            } => {
                let set: Vec<WorkerId> = (0..self.p.servers).map(server_id).collect();
                let Some(s) = self.server(e.to) else { return };
                let inc = s.inc;
                let replica = s.replicas.entry(slot).or_insert_with(|| {
                    RegisterReplica::from_durable(
                        RegisterDurable {
                            set: set.clone(),
                            ..RegisterDurable::default()
                        },
                        inc,
                    )
                });
                let reply = replica.handle(e.from, &set, request);
                let to_inc = e.from_inc;
                self.send_register(Envelope {
                    orphan: false,
                    from: e.to,
                    from_inc: inc,
                    to: e.from,
                    to_inc,
                    body: Body::Registered { task, reply },
                });
            }
            Body::Registered { task, reply } => self.registered(e.to, e.from, task, reply),
        }
    }

    fn broken(&mut self, to: WorkerId, inc: Incarnation, call: u64) {
        if self.inc_of(to).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        if self.caller(to).is_some() {
            self.caller_answer(to, call, Answer::Unavailable);
        } else {
            self.server_answer(to, call, Answer::Unavailable);
        }
    }

    fn reply(&mut self, server: WorkerId, task: u64, answer: Answer) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.remove(&task) else {
            return;
        };
        self.end_task(&t, &answer);
        if t.orphan {
            return;
        }
        if t.function == Function::Charge && t.from == server {
            // A local call: no frame.
            self.server_answer(server, t.call, answer);
            return;
        }
        self.send_call(
            Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to: t.from,
                to_inc: t.from_inc,
                body: Body::Reply {
                    call: t.call,
                    answer,
                },
            },
            Some((t.from, t.call)),
        );
    }

    /// Checks what an ended task answers.
    fn end_task(&mut self, t: &Task, answer: &Answer) {
        if t.function == Function::Charge
            && let Answer::Done(o) = answer
        {
            let known = self.outcomes.get(&t.order).is_some_and(|os| os.contains(o));
            if o.as_slice() != UNCERTAIN && !known {
                self.fail(format!(
                    "order {} answered with {:?}, which no run gave",
                    t.order,
                    String::from_utf8_lossy(o)
                ));
            }
            if let Some(run) = self.runs.get_mut(&t.order)
                && run.outcome.as_ref() == Some(o)
            {
                run.users.insert(t.root);
            }
        }
    }

    // ---- Servers ----

    #[expect(clippy::too_many_arguments, reason = "one call's fields")]
    fn task(
        &mut self,
        server: WorkerId,
        (from, from_inc, orphan): (WorkerId, Incarnation, bool),
        call: u64,
        function: Function,
        order: u64,
        amount: u64,
        request: RequestId,
        root: Root,
    ) {
        let args = encode_args(order, amount);
        let key = effect::key_hash(Function::Charge.name(), &order.to_be_bytes());
        let Some(s) = self.server(server) else { return };
        let claim = Claim {
            worker: server,
            incarnation: s.inc,
            run: s.next_run,
        };
        s.next_run += 1;
        let id = s.next_task;
        s.next_task += 1;
        s.tasks.insert(
            id,
            Task {
                from,
                from_inc,
                call,
                function,
                order,
                amount,
                request,
                root,
                attempt: 0,
                child: None,
                key,
                args: effect::args_hash(&args),
                slot: effect::slot_of(&key) % 2,
                claim,
                phase: Phase::Waiting,
                phases: 0,
                orphan,
                outcome: Vec::new(),
            },
        );
        match function {
            Function::Buy => self.attempt_child(server, id),
            Function::Charge if self.p.mutant == CallsMutant::NoRecords => self.body(server, id),
            Function::Charge => self.read(server, id, Then::Step),
        }
    }

    fn attempt_child(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let loads = s.loads.clone();
        s.choices += 1;
        let count = s.choices;
        let Some(t) = s.tasks.get(&task) else { return };
        let (order, amount, root, attempt) = (t.order, t.amount, t.root, t.attempt);
        let request = effect::child_request(
            &t.request,
            Function::Charge.name(),
            &encode_args(order, amount),
        );
        let mark = s.known.marks.get(&root.start()).copied().unwrap_or(0);
        let to = self.choose(Some(server), &loads, &request, attempt, count);
        let s = self.server(server).expect("server");
        let call = s.next_call;
        s.next_call += 1;
        s.sent.insert(call, (task, to));
        *s.loads.entry(to).or_default() += 1;
        s.tasks.get_mut(&task).expect("task").child = Some(call);
        if to == server {
            self.task(
                server,
                (server, inc, false),
                call,
                Function::Charge,
                order,
                amount,
                request,
                root,
            );
            return;
        }
        let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
        self.send_call(
            Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Call {
                    call,
                    function: Function::Charge,
                    order,
                    amount,
                    request,
                    root,
                    mark,
                },
            },
            Some((server, call)),
        );
    }

    /// The answer of a `pay.charge` that `server` called.
    fn server_answer(&mut self, server: WorkerId, call: u64, answer: Answer) {
        let Some(s) = self.server(server) else { return };
        let Some((task, to)) = s.sent.remove(&call) else {
            return;
        };
        if let Some(l) = s.loads.get_mut(&to) {
            *l = l.saturating_sub(1);
        }
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        if t.child != Some(call) {
            return;
        }
        // `pay.charge` may repeat: its effect key makes every copy one.
        if answer == Answer::Unavailable && t.attempt + 1 < ATTEMPTS {
            t.attempt += 1;
            self.report.retries += 1;
            self.attempt_child(server, task);
            return;
        }
        self.reply(server, task, answer);
    }

    fn known(&mut self, server: WorkerId) -> Known {
        let s = self.server(server).expect("server");
        let mut known = s.known.clone();
        // Its own claims whose calls are gone can no longer finish.
        let live: BTreeSet<u64> = s.tasks.values().map(|t| t.claim.run).collect();
        for run in 0..s.next_run {
            if !live.contains(&run) {
                known.stopped.insert(Claim {
                    worker: server,
                    incarnation: s.inc,
                    run,
                });
            }
        }
        known
    }

    /// Moves `task` to `phase`, with a pace for it unless it runs.
    fn enter(&mut self, server: WorkerId, task: u64, phase: Phase) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let paced = !matches!(phase, Phase::Running);
        t.phase = phase;
        t.phases += 1;
        let phase = t.phases;
        if paced {
            self.at(
                PACE,
                Event::Pace {
                    server,
                    inc,
                    task,
                    phase,
                },
            );
        }
    }

    fn read(&mut self, server: WorkerId, task: u64, then: Then) {
        let Some(s) = self.server(server) else { return };
        let (op, out) = s.client.read();
        let Some(slot) = s.tasks.get(&task).map(|t| t.slot) else {
            return;
        };
        self.enter(
            server,
            task,
            Phase::Register {
                op: Box::new(op),
                then,
            },
        );
        self.send_ops(server, task, slot, out);
    }

    fn write(
        &mut self,
        server: WorkerId,
        task: u64,
        found: Option<Vec<u8>>,
        next: &Slot,
        then: Then,
    ) {
        let Some(s) = self.server(server) else { return };
        let (op, out) = s.client.compare_and_set(found, next.encode());
        let Some(slot) = s.tasks.get(&task).map(|t| t.slot) else {
            return;
        };
        self.enter(
            server,
            task,
            Phase::Register {
                op: Box::new(op),
                then,
            },
        );
        self.send_ops(server, task, slot, out);
    }

    fn send_ops(&mut self, server: WorkerId, task: u64, slot: u64, out: Outgoing<Vec<u8>>) {
        let inc = self.inc_of(server).map_or(0, |(i, _)| i);
        for (to, request) in out {
            let to_inc = self.inc_of(to).map_or(0, |(i, _)| i);
            let e = Envelope {
                orphan: false,
                from: server,
                from_inc: inc,
                to,
                to_inc,
                body: Body::Register {
                    slot,
                    task,
                    request,
                },
            };
            self.send_register(e);
        }
    }

    fn pace(&mut self, server: WorkerId, inc: Incarnation, task: u64, phase: u64) {
        if self.inc_of(server).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        let s = self.server(server).expect("server");
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        if t.phases != phase {
            return;
        }
        match &mut t.phase {
            Phase::Register { op, .. } => {
                let out = op.tick();
                let slot = t.slot;
                self.send_ops(server, task, slot, out);
                self.at(
                    PACE,
                    Event::Pace {
                        server,
                        inc,
                        task,
                        phase,
                    },
                );
            }
            Phase::Waiting => self.read(server, task, Then::Step),
            Phase::Running => {}
        }
    }

    fn registered(&mut self, server: WorkerId, from: WorkerId, task: u64, reply: Reply<Vec<u8>>) {
        let Some(s) = self.server(server) else { return };
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let Phase::Register { op, .. } = &mut t.phase else {
            return;
        };
        let out = op.handle(from, reply);
        let slot = t.slot;
        let Some(outcome) = op.outcome().cloned() else {
            self.send_ops(server, task, slot, out);
            return;
        };
        let Phase::Register { then, .. } = std::mem::replace(&mut t.phase, Phase::Waiting) else {
            unreachable!("a register phase")
        };
        self.settled(server, task, then, outcome);
    }

    /// A task's register operation ended in `outcome`.
    fn settled(&mut self, server: WorkerId, task: u64, then: Then, outcome: Outcome<Vec<u8>>) {
        match (then, outcome) {
            (Then::Step, Outcome::Read { value, .. }) => self.step(server, task, value),
            (Then::Write { run: true }, Outcome::Swapped { .. }) => self.body(server, task),
            // Written, or taken by another, or not known: read again.
            (Then::Write { .. }, _) => self.read(server, task, Then::Step),
            (Then::Record, Outcome::Read { value, .. }) => {
                let known = self.known(server);
                let slot = decode(&value);
                let base = effect::collect(&slot, &known, self.p.retain);
                let t = &self.server(server).expect("server").tasks[&task];
                match effect::finish(&base, &t.key, t.claim, t.outcome.clone()) {
                    Some(next) => self.write(server, task, value, &next, Then::Recorded),
                    None => self.answer_outcome(server, task),
                }
            }
            (Then::Recorded, Outcome::Swapped { .. }) => self.answer_outcome(server, task),
            // A claim is recorded before its call answers.
            (Then::Recorded | Then::Record, _) => self.read(server, task, Then::Record),
            (Then::Step, _) => self.read(server, task, Then::Step),
        }
    }

    fn step(&mut self, server: WorkerId, task: u64, found: Option<Vec<u8>>) {
        let known = self.known(server);
        let slot = decode(&found);
        let base = effect::collect(&slot, &known, self.p.retain);
        let t = &self.server(server).expect("server").tasks[&task];
        let (key, args, root, claim) = (t.key, t.args, t.root, t.claim);
        match effect::step(&base, &key, &args, root, claim, &known) {
            Step::Closed | Step::Conflict => {
                self.report.refused += 1;
                self.reply(server, task, Answer::Refused);
            }
            Step::Replay(o) => {
                self.report.replays += 1;
                self.reply(server, task, Answer::Done(o));
            }
            Step::Mine => self.body(server, task),
            Step::Claim(next) => self.write(server, task, found, &next, Then::Write { run: true }),
            Step::Adopt(next) => self.write(server, task, found, &next, Then::Write { run: false }),
            Step::Uncertain(c) => {
                let next = effect::finish(&base, &key, c, UNCERTAIN.to_vec()).expect("the claim");
                self.report.uncertain += 1;
                self.write(server, task, found, &next, Then::Write { run: false });
            }
            Step::Wait(_) => self.enter(server, task, Phase::Waiting),
        }
    }

    /// Runs `pay.charge` for `task`.
    fn body(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let inc = s.inc;
        let Some(t) = s.tasks.get_mut(&task) else {
            return;
        };
        let (order, root, claim, amount) = (t.order, t.root, t.claim, t.amount);
        t.outcome = format!(
            "charged {amount} for order {order} by {}@{} run {}",
            claim.worker, claim.incarnation, claim.run
        )
        .into_bytes();
        let outcome = t.outcome.clone();
        self.enter(server, task, Phase::Running);
        if let Some(run) = self.runs.get(&order)
            && let Some(kept) = run.users.iter().find(|r| !self.gone(r)).copied()
        {
            self.fail(format!(
                "order {order} ran again for root {root:?} while root {kept:?} of its last run was kept"
            ));
        }
        self.runs.insert(
            order,
            Run {
                users: BTreeSet::from([root]),
                outcome: Some(outcome.clone()),
            },
        );
        self.outcomes.entry(order).or_default().insert(outcome);
        self.report.runs += 1;
        self.log(format!(
            "{server}@{inc} runs pay.charge {order} for {root:?}"
        ));
        let d = self.rng.range(200, 5_000);
        self.at(d, Event::Ran { server, inc, task });
    }

    fn ran(&mut self, server: WorkerId, inc: Incarnation, task: u64) {
        if self.inc_of(server).is_none_or(|(i, up)| !up || i != inc) {
            return;
        }
        if self.p.mutant == CallsMutant::NoRecords {
            self.answer_outcome(server, task);
        } else {
            self.read(server, task, Then::Record);
        }
    }

    fn answer_outcome(&mut self, server: WorkerId, task: u64) {
        let Some(s) = self.server(server) else { return };
        let Some(t) = s.tasks.get(&task) else { return };
        let o = t.outcome.clone();
        self.reply(server, task, Answer::Done(o));
    }
}

fn decode(found: &Option<Vec<u8>>) -> Slot {
    found
        .as_deref()
        .map(|b| Slot::decode(b).expect("a slot the bus wrote"))
        .unwrap_or_default()
}

fn describe(a: &Answer) -> String {
    match a {
        Answer::Done(o) => String::from_utf8_lossy(o).into_owned(),
        Answer::Refused => "refused".into(),
        Answer::Unavailable => "unavailable".into(),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Runs `p` with `seed`.
pub fn run(p: Params, seed: u64) -> Result<Report, String> {
    Bus::new(p, seed).run()
}
