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
//!   request and the pick's index, and tries up to three attempts, never
//!   twice on one server. Now and then a root call is `note.send`, a
//!   `once` function with no effect key, which goes to one server and is
//!   never repeated.
//! - **Servers** (`1..=servers`) run `shop.buy`, `pay.charge` and
//!   `note.send`. To run `shop.buy`, a server calls `pay.charge(order,
//!   amount)`, a `once` function whose effect key is the order, under the
//!   child request that the parent's request and the arguments give,
//!   choosing its server the same way, up to three attempts. A server
//!   first admits a call, and only then reads, claims or runs anything of
//!   it. A server at its limit refuses a call at admission, and its caller
//!   sends the call on to a server it has not tried, whatever the law. A
//!   refusal is no attempt, since nothing ran. Every caller keeps its
//!   attempts with NoXerve's own [`tries`]. A call ends refused only if
//!   no attempt of it may have run; after one that may have, it ends
//!   unavailable. To run `pay.charge`, a server goes through the order's
//!   effect record, as NoXerve's own code does. It reads the slot,
//!   collects it, takes the [`effect::step`], writes it by
//!   compare-and-set, runs the function once claimed, and records the
//!   outcome. Once a copy has read the record, it is never refused, as
//!   another copy may run, and a server with no room for it answers
//!   unavailable. A copy that waits for another run gives up its
//!   admission, and is admitted again before it claims. Once it claimed,
//!   it runs.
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
//! - **Retries repeat their draws.** Every draw for a request and a pick's
//!   index is the same wherever and whenever it is made.
//! - **A refusal hides nothing.** A server refuses only a call that has
//!   claimed nothing. A call that ends refused never reached a server that
//!   claimed or ran it; and a root call that ended refused reaches none
//!   after.
//! - **Once is once.** A `note.send` runs at most once for its request.
//! - **Progress.** Every root call ends.
//!
//! The same seed always gives the same event log.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use noxerve_machine::hex;
use noxerve_placement::WorkerId;
use noxerve_placement::balance::{call_pair, two_choices};
use noxerve_placement::draw::DrawKey;
use noxerve_placement::tries::{self, Attempts, Said};
use noxerve_replication::Incarnation;
use noxerve_replication::effect::{ArgsHash, Claim, KeyHash, Known, RequestId, Root, Slot};
use noxerve_replication::register::{
    Config, Operation, RegisterClient, RegisterReplica, Reply, Request,
};

use crate::bus::Rng;

mod caller;
mod faults;
mod server;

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
    /// Draws count the server's own choices instead of the pick's index:
    /// a retried call draws other workers.
    DrawByCount,
    /// A call ends refused after an attempt that may have run, as though
    /// nothing ran.
    RefusalHidesUnknown,
    /// A server claims an order's key before it admits the call, and
    /// refuses it at its limit only when it comes to run.
    ClaimsBeforeAdmission,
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
    /// Chance, per mille, while faults last, that a server is at its limit
    /// when a call reaches it, and refuses it.
    pub busy: u64,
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
            busy: 100,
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
    /// Calls that their record ended, as the key bound to other arguments, or
    /// the root over.
    pub settled: u64,
    /// Calls refused by a server at its limit.
    pub busy: u64,
    /// Runs of `note.send`.
    pub notes: u64,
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

/// The three functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Function {
    Buy,
    Charge,
    Note,
}

impl Function {
    fn name(self) -> &'static str {
        match self {
            Function::Buy => "shop.buy",
            Function::Charge => "pay.charge",
            Function::Note => "note.send",
        }
    }

    /// Whether a call of it may run again, as all but `note.send`, a
    /// `once` function with no effect key, may.
    fn may_repeat(self) -> bool {
        self != Function::Note
    }
}

/// What a call answers.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    /// The outcome of a run, as recorded.
    Done(Vec<u8>),
    /// Ended by its record, as the key holds other arguments, or the root is
    /// over.
    Settled,
    /// Refused by a server at its limit, before anything of it happened.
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
    /// For `shop.buy`, the child call's tries, and its call number.
    tries: Tries,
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
    /// The server admitted it and holds what it needs to run.
    admitted: bool,
    /// It claimed its key, or ran.
    claimed: bool,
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
    function: Function,
    root: Root,
    order: u64,
    amount: u64,
    tries: Tries,
    to: WorkerId,
}

/// The attempts of one call, kept as NoXerve keeps them.
#[derive(Clone, Debug, Default)]
struct Tries {
    /// The servers tried, which are never tried again, and the attempts
    /// that count.
    attempts: Attempts,
    /// What the attempts say of the call's outcome.
    tried: tries::Tried<Answer>,
}

impl Tries {
    /// What `answer` says of the call's outcome.
    fn said(answer: &Answer) -> Said {
        match answer {
            Answer::Done(_) | Answer::Settled => Said::Answer,
            Answer::Refused => Said::Refused,
            Answer::Unavailable => Said::Unknown,
        }
    }

    /// The index of the next pick, which names its draws, the count of
    /// every server chosen so far, refused or not.
    fn pick(&self) -> u32 {
        u32::try_from(self.attempts.tried().len()).expect("few picks")
    }

    /// An attempt goes to server `to`.
    fn send(&mut self, to: WorkerId) {
        self.attempts.send(to);
        self.tried.sent(to, Answer::Unavailable);
    }

    /// The attempt at `to` gave `answer`. Says whether the call goes on
    /// to another server, of the `servers` there are, for a function that
    /// may run again if `may_repeat`, as NoXerve's calls go on.
    fn goes_on(&mut self, to: WorkerId, answer: &Answer, servers: usize, may_repeat: bool) -> bool {
        let said = Self::said(answer);
        self.attempts.ended(said);
        self.tried.ended(to, said, Some(answer));
        self.attempts.tried().len() < servers && self.attempts.goes_on(said, may_repeat, ATTEMPTS)
    }

    /// The call's answer when its last attempt gave `last`, a refusal only
    /// if no attempt may have run.
    fn answer(&self, last: Answer, mutant: CallsMutant) -> Answer {
        if mutant == CallsMutant::RefusalHidesUnknown {
            return last;
        }
        let said = Self::said(&last);
        let last = if said == Said::Answer {
            Ok(last)
        } else {
            Err(last)
        };
        match self.tried.answer(last, said) {
            Ok(a) | Err(a) => a,
        }
    }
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
    /// The requests a server claimed or ran a call of, with the start that
    /// sent the call. Copies from other parents' attempts are other calls.
    reached: BTreeSet<(RequestId, WorkerId, Incarnation)>,
    /// The requests of root calls that ended refused.
    ended_refused: BTreeSet<RequestId>,
    /// The runs of each `note.send` request.
    notes: BTreeMap<RequestId, u32>,
    report: Report,
    error: Option<String>,
}

const PACE: u64 = 1_000;
const ATTEMPTS: usize = 3;
const UNCERTAIN: &[u8] = b"may or may not have taken effect";
const NOTED: &[u8] = b"noted";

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
            reached: BTreeSet::new(),
            ended_refused: BTreeSet::new(),
            notes: BTreeMap::new(),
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

    /// Chooses the server for pick `attempt` of `request`, by two choices
    /// over the draws of the request and the pick, among those not
    /// `tried`, and checks that the draws are those of every earlier choice
    /// for the same pick.
    fn choose(
        &mut self,
        local: Option<WorkerId>,
        loads: &BTreeMap<WorkerId, u64>,
        request: &RequestId,
        (attempt, count): (u32, u64),
        tried: &[WorkerId],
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
        let members: Vec<WorkerId> = (0..self.p.servers)
            .map(server_id)
            .filter(|w| !tried.contains(w))
            .collect();
        let local = local.filter(|w| !tried.contains(w));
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

    /// Checks a call of `request` that the start `from` sent and that ends
    /// with `answer`. A refusal says that no server claimed or ran it.
    fn ends(
        &mut self,
        request: RequestId,
        from: (WorkerId, Incarnation),
        answer: &Answer,
        root: bool,
    ) {
        if *answer != Answer::Refused {
            return;
        }
        if self.reached.contains(&(request, from.0, from.1)) {
            self.fail(format!(
                "request {} ended refused, after a server claimed or ran it",
                hex(&request)
            ));
        }
        if root {
            self.ended_refused.insert(request);
        }
    }

    /// A server claims or runs a call of `request` that the start `from`
    /// sent, a root call's if `root`.
    fn reaches(&mut self, request: RequestId, from: (WorkerId, Incarnation), root: bool) {
        self.reached.insert((request, from.0, from.1));
        if root && self.ended_refused.contains(&request) {
            self.fail(format!(
                "request {} reached a server after it ended refused",
                hex(&request)
            ));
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
        Answer::Settled => "settled".into(),
        Answer::Refused => "refused".into(),
        Answer::Unavailable => "unavailable".into(),
    }
}

/// Runs `p` with `seed`.
pub fn run(p: Params, seed: u64) -> Result<Report, String> {
    Bus::new(p, seed).run()
}
