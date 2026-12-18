//! Runs the register in a deterministic simulated network (random delays,
//! loss, duplication, crashed replicas, concurrent clients, epoch changes)
//! with reads, writes and compare-and-sets, and checks every history for
//! linearizability and every operation for completion.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_replication::register::{
    Answer, Config, Operation, Outcome, Outgoing, Recovery, RegisterClient, RegisterReplica, Reply,
    Request, Tag,
};

// ---------------------------------------------------------------------------
// Linearizability checker for a single read/write register.
// ---------------------------------------------------------------------------

/// What an operation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Write(u64),
    /// The value returned; `None` means the register was never written.
    Read(Option<u64>),
    /// A compare-and-set of `expected` to `new`, and what it found: `None`
    /// if it swapped (or did not complete), else the value it found.
    Cas {
        expected: Option<u64>,
        new: u64,
        found: Option<Option<u64>>,
    },
}

/// One operation of a history. Times are positions in one global order of
/// events; `response` is `None` for an operation that never completed.
#[derive(Clone, Copy, Debug)]
struct HistOp {
    invoke: u64,
    response: Option<u64>,
    action: Action,
}

/// Whether some order of the operations, consistent with real time, explains
/// every read (Wing and Gong's search, with memoization as in Lowe's
/// refinement). Incomplete writes may or may not have taken effect;
/// incomplete reads tell nothing and are dropped.
fn linearizable(history: &[HistOp]) -> bool {
    let ops: Vec<HistOp> = history
        .iter()
        .copied()
        .filter(|o| o.response.is_some() || !matches!(o.action, Action::Read(_)))
        .collect();
    assert!(ops.len() <= 128, "history too long for the checker");
    let mut seen = BTreeSet::new();
    search(&ops, 0, None, &mut seen)
}

fn search(
    ops: &[HistOp],
    done: u128,
    value: Option<u64>,
    seen: &mut BTreeSet<(u128, Option<u64>)>,
) -> bool {
    let open = |i: usize| done & (1 << i) == 0;
    if (0..ops.len()).all(|i| !open(i) || ops[i].response.is_none()) {
        return true;
    }
    if !seen.insert((done, value)) {
        return false;
    }
    // An operation can go next only if no open operation completed before it
    // was invoked.
    let first_response = (0..ops.len())
        .filter(|&i| open(i))
        .filter_map(|i| ops[i].response)
        .min()
        .unwrap_or(u64::MAX);
    for i in (0..ops.len()).filter(|&i| open(i) && ops[i].invoke < first_response) {
        let next = match ops[i].action {
            Action::Write(v) => Some(v),
            Action::Read(r) if r == value => value,
            Action::Read(_) => continue,
            // Swapped, or did not complete and takes effect now.
            Action::Cas {
                expected,
                new,
                found: None,
            } if expected == value => Some(new),
            // Did not complete, and finds another value: no effect.
            Action::Cas { found: None, .. } if ops[i].response.is_none() => value,
            Action::Cas { found: None, .. } => continue,
            Action::Cas {
                expected,
                found: Some(f),
                ..
            } if f == value && f != expected => value,
            Action::Cas { .. } => continue,
        };
        if search(ops, done | (1 << i), next, seen) {
            return true;
        }
    }
    false
}

fn op(invoke: u64, response: Option<u64>, action: Action) -> HistOp {
    HistOp {
        invoke,
        response,
        action,
    }
}

#[test]
fn checker_accepts_concurrent_and_rejects_stale_reads() {
    use Action::*;
    // Sequential.
    assert!(linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, Some(3), Read(Some(1)))
    ]));
    // A read overlapping a write may see either value.
    assert!(linearizable(&[
        op(0, Some(5), Write(1)),
        op(1, Some(2), Read(None)),
        op(3, Some(4), Read(Some(1))),
    ]));
    // New-old inversion: a read after a read that saw 1 sees the old value.
    assert!(!linearizable(&[
        op(0, Some(9), Write(1)),
        op(1, Some(2), Read(Some(1))),
        op(3, Some(4), Read(None)),
    ]));
    // A read after a completed write sees an older value.
    assert!(!linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, Some(3), Write(2)),
        op(4, Some(5), Read(Some(1))),
    ]));
    // A value nobody wrote.
    assert!(!linearizable(&[op(0, Some(1), Read(Some(7)))]));
    let cas = |expected, new, found| Cas {
        expected,
        new,
        found,
    };
    // Two compare-and-sets from the same value: only one may swap.
    assert!(!linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, Some(5), cas(Some(1), 2, None)),
        op(3, Some(6), cas(Some(1), 3, None)),
    ]));
    assert!(linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, Some(5), cas(Some(1), 2, None)),
        op(3, Some(6), cas(Some(1), 3, Some(Some(2)))),
        op(7, Some(8), Read(Some(2))),
    ]));
    // A mismatch must report the value then held.
    assert!(!linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, Some(3), cas(Some(5), 2, Some(None))),
    ]));
    // A compare-and-set that did not complete may have swapped.
    assert!(linearizable(&[
        op(0, Some(1), Write(1)),
        op(2, None, cas(Some(1), 2, None)),
        op(3, Some(4), Read(Some(2))),
    ]));
    // An incomplete write may have taken effect, or not.
    assert!(linearizable(&[
        op(0, None, Write(1)),
        op(2, Some(3), Read(Some(1)))
    ]));
    assert!(linearizable(&[
        op(0, None, Write(1)),
        op(2, Some(3), Read(None))
    ]));
}

// ---------------------------------------------------------------------------
// Deterministic simulated network.
// ---------------------------------------------------------------------------

/// SplitMix64: small, deterministic, good enough for a simulation.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn percent(&mut self, p: u64) -> bool {
        self.below(100) < p
    }
}

enum Event {
    ToReplica {
        to: u64,
        from: usize,
        request: Request<u64>,
    },
    ToClient {
        to: usize,
        from: u64,
        reply: Reply<u64>,
    },
    /// Resend if the client's operation `op` is still running.
    Timer {
        client: usize,
        op: u64,
    },
    Start(usize),
    Crash(u64),
    /// The client learns a newer view.
    NewEpoch(usize),
}

struct Client {
    client: RegisterClient,
    running: Option<(Operation<u64>, usize)>,
    left: usize,
    /// The last value this client read or wrote, which its compare-and-sets
    /// expect.
    last: Option<u64>,
}

struct Settings {
    replicas: u64,
    clients: usize,
    ops_per_client: usize,
    loss: u64,
    duplicate: u64,
    max_delay: u64,
    resend_after: u64,
    crashes: usize,
    epoch_changes: usize,
    /// Share of operations, in percent, that are writes; reads take 30,
    /// and compare-and-sets the rest.
    writes: u64,
}

struct Sim {
    rng: Rng,
    s: Settings,
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), Event>,
    /// Replica `id` is at index `id - 1`; `false` once crashed.
    replicas: Vec<(RegisterReplica<u64>, bool)>,
    clients: Vec<Client>,
    history: Vec<HistOp>,
    order: u64,
    next_value: u64,
    /// Operations that were fenced at least once.
    fenced: usize,
    /// Operations that ended, and how compare-and-sets ended.
    ended: usize,
    swapped: usize,
    mismatched: usize,
    conflicts: usize,
    write_conflicts: usize,
}

const CLIENT_BASE: u64 = 1000;

impl Sim {
    fn new(seed: u64, s: Settings) -> Self {
        let config = Config::majority(1..=s.replicas).expect("replicas");
        let mut sim = Self {
            rng: Rng(seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            replicas: (0..s.replicas)
                .map(|_| (RegisterReplica::new(1), true))
                .collect(),
            clients: (0..s.clients)
                .map(|i| Client {
                    client: RegisterClient::new(CLIENT_BASE + i as u64, 1, config.clone(), 1),
                    running: None,
                    left: s.ops_per_client,
                    last: None,
                })
                .collect(),
            history: Vec::new(),
            order: 0,
            next_value: 1,
            fenced: 0,
            ended: 0,
            swapped: 0,
            mismatched: 0,
            conflicts: 0,
            write_conflicts: 0,
            s,
        };
        for c in 0..sim.s.clients {
            let at = sim.rng.below(20);
            sim.at(at, Event::Start(c));
        }
        // Crash a random minority, at random times.
        let mut ids: Vec<u64> = (1..=sim.s.replicas).collect();
        for _ in 0..sim.s.crashes {
            let id = ids.swap_remove(sim.rng.below(ids.len() as u64) as usize);
            let at = sim.rng.below(400);
            sim.at(at, Event::Crash(id));
        }
        for _ in 0..sim.s.epoch_changes {
            let c = sim.rng.below(sim.s.clients as u64) as usize;
            let at = sim.rng.below(600);
            sim.at(at, Event::NewEpoch(c));
        }
        sim
    }

    fn at(&mut self, delay: u64, event: Event) {
        self.seq += 1;
        self.queue.insert((self.now + delay, self.seq), event);
    }

    /// Sends over the lossy network.
    fn send(&mut self, make: impl Fn() -> Event) {
        if self.rng.percent(self.s.loss) {
            return;
        }
        let copies = if self.rng.percent(self.s.duplicate) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let delay = 1 + self.rng.below(self.s.max_delay);
            self.at(delay, make());
        }
    }

    fn send_requests(&mut self, from: usize, out: Vec<(u64, Request<u64>)>) {
        for (to, request) in out {
            self.send(|| Event::ToReplica {
                to,
                from,
                request: request.clone(),
            });
        }
    }

    fn tick(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    fn start(&mut self, c: usize) {
        let invoke = self.tick();
        let pick = self.rng.below(100);
        let client = &mut self.clients[c];
        client.left -= 1;
        let writes = self.s.writes;
        let ((op, out), action) = if pick < writes {
            let v = self.next_value;
            self.next_value += 1;
            (client.client.write(v), Action::Write(v))
        } else if pick < writes + 30 + (40 - writes) {
            let v = self.next_value;
            self.next_value += 1;
            let expected = client.last;
            (
                client.client.compare_and_set(expected, v),
                Action::Cas {
                    expected,
                    new: v,
                    found: None,
                },
            )
        } else {
            (client.client.read(), Action::Read(None))
        };
        let id = op.id().op;
        client.running = Some((op, self.history.len()));
        self.history.push(HistOp {
            invoke,
            response: None,
            action,
        });
        self.send_requests(c, out);
        self.at(self.s.resend_after, Event::Timer { client: c, op: id });
    }

    fn step(&mut self) -> bool {
        let Some(((time, _), event)) = self.queue.pop_first() else {
            return false;
        };
        self.now = time;
        match event {
            Event::Start(c) => self.start(c),
            Event::Crash(id) => self.replicas[id as usize - 1].1 = false,
            Event::NewEpoch(c) => {
                let client = &mut self.clients[c].client;
                client.observe_epoch(client.epoch() + 1);
            }
            Event::ToReplica { to, from, request } => {
                let (replica, up) = &mut self.replicas[to as usize - 1];
                if *up {
                    let reply = replica.handle(from as u64, &[], request);
                    self.send(|| Event::ToClient {
                        to: from,
                        from: to,
                        reply: reply.clone(),
                    });
                }
            }
            Event::ToClient { to, from, reply } => {
                let Some((op, idx)) = &mut self.clients[to].running else {
                    return true;
                };
                let idx = *idx;
                let out = op.handle(from, reply);
                let outcome = op.outcome().cloned();
                let epoch = op.epoch();
                let fenced = op.id().attempt > 0;
                self.send_requests(to, out);
                if let Some(outcome) = outcome {
                    let response = self.tick();
                    self.fenced += usize::from(fenced);
                    self.ended += 1;
                    let h = &mut self.history[idx];
                    // A conflict may or may not have taken effect: the
                    // operation stays open forever.
                    if outcome != Outcome::Conflict {
                        h.response = Some(response);
                    }
                    let last = &mut self.clients[to].last;
                    match (outcome, &mut h.action) {
                        (Outcome::Read { value, .. }, a) => {
                            *a = Action::Read(value);
                            *last = value;
                        }
                        (Outcome::Mismatch { value, .. }, Action::Cas { found, .. }) => {
                            *found = Some(value);
                            *last = value;
                            self.mismatched += 1;
                        }
                        (Outcome::Swapped { .. }, Action::Cas { new, .. }) => {
                            *last = Some(*new);
                            self.swapped += 1;
                        }
                        (Outcome::Written { .. }, Action::Write(v)) => *last = Some(*v),
                        (Outcome::Conflict, Action::Cas { .. }) => self.conflicts += 1,
                        (Outcome::Conflict, _) => self.write_conflicts += 1,
                        (o, a) => panic!("{o:?} ends {a:?}"),
                    }
                    let client = &mut self.clients[to];
                    client.client.observe_epoch(epoch);
                    client.running = None;
                    if client.left > 0 {
                        let think = self.rng.below(30);
                        self.at(think, Event::Start(to));
                    }
                }
            }
            Event::Timer { client, op } => {
                if let Some((running, _)) = &mut self.clients[client].running
                    && running.id().op == op
                {
                    let out = running.tick();
                    self.send_requests(client, out);
                    self.at(self.s.resend_after, Event::Timer { client, op });
                }
            }
        }
        true
    }

    /// Runs until nothing is left to do, or until `until`.
    fn run(&mut self, until: u64) {
        while self.now < until && self.step() {}
    }

    fn all_done(&self) -> bool {
        self.history.len() == self.s.clients * self.s.ops_per_client
            && self.ended == self.history.len()
    }
}

/// What a sweep of seeds counted.
#[derive(Debug, Default)]
struct Counts {
    fenced: usize,
    swapped: usize,
    mismatched: usize,
    conflicts: usize,
    write_conflicts: usize,
}

/// Runs the seeds of `NOXERVE_SIM_SEEDS` (default 300) with `writes`
/// percent of writes, and checks each for linearizability and completion.
fn sweep(writes: u64) -> Counts {
    // More seeds: NOXERVE_SIM_SEEDS=10000 cargo test ...
    let seeds = std::env::var("NOXERVE_SIM_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let first: u64 = std::env::var("NOXERVE_SIM_FIRST")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut counts = Counts::default();
    for seed in first..first + seeds {
        let replicas = if seed % 2 == 0 { 3 } else { 5 };
        let mut sim = Sim::new(
            seed,
            Settings {
                replicas,
                clients: 3 + (seed % 3) as usize,
                ops_per_client: 6,
                loss: 15,
                duplicate: 5,
                max_delay: 40,
                resend_after: 80,
                // f = ⌊(n − 1) / 2⌋.
                crashes: ((replicas - 1) / 2) as usize,
                epoch_changes: (seed % 4) as usize,
                writes,
            },
        );
        sim.run(1_000_000);
        assert!(sim.all_done(), "seed {seed}: an operation did not complete");
        assert!(
            linearizable(&sim.history),
            "seed {seed}: not linearizable:\n{}",
            sim.history
                .iter()
                .map(|h| format!("{:?}..{:?} {:?}", h.invoke, h.response, h.action))
                .collect::<Vec<_>>()
                .join("\n")
        );
        counts.fenced += sim.fenced;
        counts.swapped += sim.swapped;
        counts.mismatched += sim.mismatched;
        counts.conflicts += sim.conflicts;
        counts.write_conflicts += sim.write_conflicts;
    }
    eprintln!("{writes}% writes: {counts:?}");
    counts
}

#[test]
fn linearizable_and_live_with_a_minority_crashed() {
    let c = sweep(40);
    assert!(c.fenced > 0, "no operation was ever fenced");
    assert!(
        c.swapped > 0 && c.mismatched > 0,
        "compare-and-sets: {} swapped, {} found another value",
        c.swapped,
        c.mismatched
    );
}

/// Compare-and-sets alone, contending for one key, as a counter or a rate
/// limiter runs them: every one is decided, swapped or mismatched, unless
/// two or more other rounds replaced values after its first store.
#[test]
fn contending_compare_and_sets_are_decided() {
    let c = sweep(0);
    assert_eq!(c.write_conflicts, 0);
    let decided = c.swapped + c.mismatched;
    assert!(
        c.conflicts * 50 <= decided,
        "{} of {} compare-and-sets in conflict",
        c.conflicts,
        decided + c.conflicts
    );
}

#[test]
fn no_progress_without_a_majority() {
    let mut sim = Sim::new(
        7,
        Settings {
            replicas: 3,
            clients: 2,
            ops_per_client: 3,
            loss: 0,
            duplicate: 0,
            max_delay: 10,
            resend_after: 50,
            crashes: 0,
            epoch_changes: 0,
            writes: 40,
        },
    );
    sim.replicas[0].1 = false;
    sim.replicas[2].1 = false;
    sim.run(20_000);
    assert_eq!(sim.ended, 0);
    assert!(sim.history.iter().all(|h| h.response.is_none()));
    // Safety holds all the same.
    assert!(linearizable(&sim.history));
}

// ---------------------------------------------------------------------------
// A group that grows: workers join one by one after the key was first used
// on fewer workers than its replica count.
// ---------------------------------------------------------------------------

/// What a growing group's members exchange.
#[derive(Clone)]
enum GrowEvent {
    /// A register request, for the set `set`.
    ToServer {
        to: u64,
        from: u64,
        set: Vec<u64>,
        request: Request<u64>,
    },
    ToClient {
        to: usize,
        from: u64,
        reply: Reply<u64>,
    },
    /// The answer to a server whose replica recovers.
    ToRecovery {
        to: u64,
        from: u64,
        reply: Reply<u64>,
    },
    /// A server's recovery asks again those that have not answered.
    RecoverTimer(u64),
    /// A server may lose its state now.
    Lose,
    /// A joiner asks a member for the sets its keys are pinned to.
    Keys {
        to: u64,
        from: u64,
    },
    /// The member's answer: its key's pin, if any.
    KeysAnswer {
        to: u64,
        from: u64,
        pin: Listed,
    },
    /// Server `id` joins the group.
    Join(u64),
    /// A client learns that a server joined.
    Learn {
        client: usize,
        server: u64,
    },
    /// A joiner that has not caught up asks again.
    CatchUpTimer(u64),
    ClientTimer {
        client: usize,
        run: u64,
    },
    Start(usize),
    Crash(u64),
    /// A client that runs a growth is gone for good.
    Kill(usize),
}

/// A pinned set, and the set it grew from.
type Pin = (Vec<u64>, Vec<u64>);

/// What the workers answered to a listing.
type Named = Vec<(u64, Listed)>;

/// What a worker answers to a listing.
#[derive(Clone, Debug)]
struct Listed {
    /// The key's set it knows.
    pin: Pin,
    /// It lost its state and has not found out what it held.
    lost: bool,
}

/// The set that worker `me` takes for the key's, of those named as it
/// caught up, and the other first sets named: the rule of the runtime
/// library. `lost` says that it lost its state.
fn known_set(me: u64, lost: bool, named: &[(u64, Listed)]) -> (Pin, Vec<Vec<u64>>) {
    let pins = || (named.iter()).filter(|(_, l)| !l.pin.0.is_empty());
    let grown = pins().filter(|(_, l)| !l.pin.1.is_empty());
    if let Some((_, l)) = grown.max_by_key(|(_, l)| l.pin.0.len()) {
        return (l.pin.clone(), Vec::new());
    }
    let first: BTreeSet<Vec<u64>> = pins().map(|(_, l)| l.pin.0.clone()).collect();
    let votes = |set: &Vec<u64>| {
        let on = |(w, l): &&(u64, Listed)| set.contains(w) && !l.lost && l.pin.0 == *set;
        named.iter().filter(on).count()
    };
    let open = |set: &Vec<u64>| {
        let gone = named.iter().filter(|(w, l)| set.contains(w) && l.lost);
        gone.count() + usize::from(lost && set.contains(&me))
    };
    let widest = |keep: &dyn Fn(&Vec<u64>) -> bool| {
        let sets = first.iter().filter(|set| keep(set));
        sets.max_by_key(|set| set.len()).cloned()
    };
    let possible = |set: &Vec<u64>| votes(set) + open(set) > set.len() / 2;
    let set = widest(&|set| votes(set) > set.len() / 2)
        .or_else(|| widest(&|set| possible(set) && !set.contains(&me)))
        .or_else(|| widest(&possible))
        .unwrap_or_default();
    let rivals = first.into_iter().filter(|other| *other != set).collect();
    ((set, Vec::new()), rivals)
}

struct Server {
    up: bool,
    incarnation: u64,
    replica: RegisterReplica<u64>,
    /// It lost its state, and has not learned the key's set again.
    lost: bool,
    recovery: Option<Recovery<u64>>,
    /// The workers it knows: register sets are placed among them.
    universe: BTreeSet<u64>,
    /// While catching up: the members still to answer, and what the others
    /// answered.
    catching_up: Option<(BTreeSet<u64>, Named)>,
    /// When the store it is busy with ends: it decides one request at a
    /// time, and answers once the change is stored.
    busy: u64,
}

/// An operation of the history, before it starts.
#[derive(Clone, Copy)]
enum Plan {
    Read,
    Write(u64),
    Cas(Option<u64>, u64),
}

/// What a client runs: an operation of the history, which starts once the
/// key's set settled, and a growth it runs first if the key's set is
/// smaller than its universe allows.
struct Driver {
    plan: Plan,
    op: Option<Operation<u64>>,
    idx: usize,
    grow: Option<Operation<u64>>,
    /// The set that growth moves to.
    to: Vec<u64>,
    /// Counts the runs, so a timer of an earlier one is ignored.
    run: u64,
    /// Moves between sets so far.
    hops: usize,
    /// When the growth began, the largest ballot it froze with, and how
    /// many ballots it took.
    growing: (u64, Option<Tag>, usize),
}

struct GrowClient {
    id: u64,
    universe: BTreeSet<u64>,
    /// The set a replica last named for the key, or a growth ended with.
    pin: Option<Vec<u64>>,
    next_op: u64,
    running: Option<Driver>,
    left: usize,
    last: Option<u64>,
}

struct GrowSim {
    rng: Rng,
    replicas: usize,
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), GrowEvent>,
    /// Server `id` at index `id - 1`.
    servers: Vec<Server>,
    /// Placement: servers in rank order for the key.
    rank: Vec<u64>,
    joined: Vec<u64>,
    clients: Vec<GrowClient>,
    history: Vec<HistOp>,
    order: u64,
    next_value: u64,
    ended: usize,
    grown: usize,
    loss: u64,
    max_delay: u64,
    resend_after: u64,
    /// The largest set any replica was pinned to.
    widest: usize,
    /// The bug this guards against: a joiner answers at once, without
    /// learning the key's pin first.
    skip_catch_up: bool,
    /// Joiners that a growth added before they caught up.
    awaited: usize,
    /// How long a replica takes to store a change: from, and how much more
    /// at most.
    store: (u64, u64),
    /// One client is killed at some step of a growth it runs; the client,
    /// once it was.
    kill: bool,
    killed: Option<usize>,
    /// How many more times a server loses its state, and how many did.
    losses: usize,
    lost: usize,
    /// Growths given up because too few workers of the new set were ready.
    given_up: usize,
    /// The longest growth, and the most ballots one took.
    longest: u64,
    ballots: usize,
}

/// A request, shown short in a log.
fn short(text: &str) -> String {
    text.split(" {").next().unwrap_or(text).to_string()
}

/// The first `k` workers of `rank` among `members`, sorted.
fn placed(rank: &[u64], members: &BTreeSet<u64>, k: usize) -> Vec<u64> {
    let mut set: Vec<u64> = rank
        .iter()
        .copied()
        .filter(|w| members.contains(w))
        .take(k)
        .collect();
    set.sort_unstable();
    set
}

impl GrowSim {
    /// `first` servers start together; `total − first` join later, one
    /// after another, once the first operation completed. Clients learn of
    /// each join after their own delay.
    fn new(seed: u64, first: usize, total: usize, replicas: usize, clients: usize) -> Self {
        let mut rng = Rng(seed);
        let mut rank: Vec<u64> = (1..=total as u64).collect();
        for i in (1..rank.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            rank.swap(i, j);
        }
        let initial: BTreeSet<u64> = (1..=first as u64).collect();
        let mut sim = Self {
            rng,
            replicas,
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            servers: (1..=total as u64)
                .map(|id| Server {
                    up: id <= first as u64,
                    incarnation: 1,
                    lost: false,
                    recovery: None,
                    replica: RegisterReplica::new(1),
                    universe: if id <= first as u64 {
                        initial.clone()
                    } else {
                        BTreeSet::new()
                    },
                    catching_up: None,
                    busy: 0,
                })
                .collect(),
            rank,
            joined: (1..=first as u64).collect(),
            clients: (0..clients)
                .map(|i| GrowClient {
                    id: CLIENT_BASE + i as u64,
                    universe: initial.clone(),
                    pin: None,
                    next_op: 0,
                    running: None,
                    left: 8,
                    last: None,
                })
                .collect(),
            history: Vec::new(),
            order: 0,
            next_value: 1,
            ended: 0,
            grown: 0,
            loss: 10,
            max_delay: 40,
            resend_after: 80,
            widest: 0,
            skip_catch_up: false,
            awaited: 0,
            store: (0, 0),
            kill: false,
            killed: None,
            losses: 0,
            lost: 0,
            given_up: 0,
            longest: 0,
            ballots: 0,
        };
        // One client uses the key first, alone; the others start after it.
        sim.at(0, GrowEvent::Start(0));
        sim
    }

    fn at(&mut self, delay: u64, event: GrowEvent) {
        self.seq += 1;
        self.queue.insert((self.now + delay, self.seq), event);
    }

    fn send(&mut self, event: GrowEvent) {
        if self.rng.percent(self.loss) {
            return;
        }
        let copies = if self.rng.percent(5) { 2 } else { 1 };
        for _ in 0..copies {
            let delay = 1 + self.rng.below(self.max_delay);
            self.at(delay, event.clone());
        }
    }

    fn tick(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    /// The set client `c` runs on: its pin, or placement over its universe.
    fn set_of(&self, c: usize) -> Vec<u64> {
        let client = &self.clients[c];
        client.pin.clone().unwrap_or_else(|| {
            placed(
                &self.rank,
                &client.universe,
                self.replicas.min(client.universe.len()),
            )
        })
    }

    /// The set a growth of `set` moves to: `set`, filled up to the replica
    /// count with the workers of the client's universe that rank first.
    fn grown(&self, c: usize, set: &[u64]) -> Option<Vec<u64>> {
        let universe = &self.clients[c].universe;
        let k = self.replicas.min(universe.len());
        if set.len() >= k {
            return None;
        }
        let mut to: Vec<u64> = set.to_vec();
        to.extend(
            self.rank
                .iter()
                .copied()
                .filter(|w| universe.contains(w) && !set.contains(w))
                .take(k - set.len()),
        );
        to.sort_unstable();
        Some(to)
    }

    fn config(set: &[u64]) -> Config {
        Config::majority(set.iter().copied()).expect("a set")
    }

    fn send_out(&mut self, c: usize, set: &[u64], out: Vec<(u64, Request<u64>)>) {
        let from = self.clients[c].id;
        for (to, request) in out {
            if let Request::Freeze { ballot, .. } = &request
                && *ballot > Tag::default()
                && let Some(d) = &mut self.clients[c].running
                && Some(*ballot) > d.growing.1
            {
                d.growing.1 = Some(*ballot);
                d.growing.2 += 1;
                self.ballots = self.ballots.max(d.growing.2);
            }
            self.send(GrowEvent::ToServer {
                to,
                from,
                set: set.to_vec(),
                request,
            });
        }
    }

    fn arm(&mut self, c: usize) {
        if let Some(d) = &mut self.clients[c].running {
            d.run += 1;
            let run = d.run;
            self.at(self.resend_after, GrowEvent::ClientTimer { client: c, run });
        }
    }

    fn start(&mut self, c: usize) {
        let invoke = self.tick();
        let pick = self.rng.below(100);
        let (plan, action) = if pick < 30 {
            let v = self.next_value;
            self.next_value += 1;
            (Plan::Write(v), Action::Write(v))
        } else if pick < 65 {
            let v = self.next_value;
            self.next_value += 1;
            let expected = self.clients[c].last;
            (
                Plan::Cas(expected, v),
                Action::Cas {
                    expected,
                    new: v,
                    found: None,
                },
            )
        } else {
            (Plan::Read, Action::Read(None))
        };
        let client = &mut self.clients[c];
        client.left -= 1;
        client.running = Some(Driver {
            plan,
            op: None,
            idx: self.history.len(),
            grow: None,
            to: Vec::new(),
            run: 0,
            hops: 0,
            growing: (0, None, 0),
        });
        self.history.push(HistOp {
            invoke,
            response: None,
            action,
        });
        let set = self.set_of(c);
        self.proceed(c, set);
        self.arm(c);
    }

    /// The sets in use: those that a replica belongs to, awaits or sealed,
    /// and those that a client runs on or grows to.
    fn in_use(&self) -> BTreeSet<Vec<u64>> {
        let mut sets = BTreeSet::new();
        for s in &self.servers {
            let d = s.replica.durable();
            sets.insert(d.set.clone());
            sets.extend(d.sealed.iter().map(|s| s.to.clone()));
        }
        for c in 0..self.clients.len() {
            let set = self.set_of(c);
            sets.extend(self.grown(c, &set));
            sets.insert(set);
            let running = self.clients[c].running.as_ref();
            sets.extend(running.filter(|d| d.grow.is_some()).map(|d| d.to.clone()));
        }
        sets
    }

    /// A server loses its state, if every set in use keeps as many that
    /// know theirs as a recovery reads, and starts again.
    fn lose(&mut self) {
        let sets = self.in_use();
        let ready = |s: &Server| s.up && s.catching_up.is_none() && !s.replica.is_recovering();
        let spared = |id: u64| {
            sets.iter().filter(|set| set.contains(&id)).all(|set| {
                let others = set.iter().filter(|&&w| w != id);
                let know = others.filter(|&&w| ready(&self.servers[w as usize - 1]));
                know.count() > (set.len() - 1) / 2
            })
        };
        let able: Vec<u64> = (1..=self.servers.len() as u64)
            .filter(|&id| ready(&self.servers[id as usize - 1]) && spared(id))
            .collect();
        if !able.is_empty() {
            let id = able[self.rng.below(able.len() as u64) as usize];
            let others = self.joined.iter().copied().filter(|&w| w != id).collect();
            let s = &mut self.servers[id as usize - 1];
            s.incarnation += 1;
            s.lost = true;
            s.replica = RegisterReplica::recovering(s.incarnation);
            s.catching_up = Some((others, Default::default()));
            self.losses -= 1;
            self.lost += 1;
            let after = self.rng.below(400);
            self.at(after, GrowEvent::CatchUpTimer(id));
        }
        if self.losses > 0 {
            let next = 50 + self.rng.below(600);
            self.at(next, GrowEvent::Lose);
        }
    }

    /// Server `id` goes on with the recovery of its replica.
    fn recover(&mut self, id: u64, set: Vec<u64>, out: Outgoing<u64>) {
        for (to, request) in out {
            self.send(GrowEvent::ToServer {
                to,
                from: id,
                set: set.clone(),
                request,
            });
        }
        let s = &mut self.servers[id as usize - 1];
        if let Some(found) = s.recovery.as_ref().and_then(Recovery::done) {
            s.replica.recover(&found);
            s.recovery = None;
        }
    }

    /// Goes on on `set`: grows it if it is smaller than the client's
    /// universe allows, else runs the operation there, again if it ended in
    /// a move.
    fn proceed(&mut self, c: usize, set: Vec<u64>) {
        let to = self.grown(c, &set);
        let config = Self::config(&set);
        self.run_on(c, set, config, to);
    }

    /// Runs the growth of `set` to `to`, or the operation on `set`.
    fn run_on(&mut self, c: usize, set: Vec<u64>, config: Config, to: Option<Vec<u64>>) {
        let client = &mut self.clients[c];
        client.next_op += 1;
        let me = (client.id, 1);
        let n = client.next_op;
        let d = client.running.as_mut().expect("running");
        d.hops += 1;
        if std::env::var("NOXERVE_SIM_LOG").is_ok() {
            eprintln!(
                "{} client {} hop {} on {set:?}, grow to {to:?}, op {:?}",
                self.now,
                client.id,
                d.hops,
                d.op.as_ref().and_then(|o| o.outcome().cloned())
            );
        }
        if d.hops > 40 {
            // Gives up: the operation stays open, and the run fails its
            // completion check.
            client.running = None;
            return;
        }
        let out = if let Some(to) = to {
            let (g, out) = Operation::grow(me, config, 0, n, to.clone());
            d.to = to;
            d.grow = Some(g);
            d.growing = (self.now, None, 0);
            if self.kill && self.killed.is_none() {
                let at = self.now + self.rng.below(1_500);
                self.seq += 1;
                self.queue.insert((at, self.seq), GrowEvent::Kill(c));
            }
            out
        } else if let Some(op) = &mut d.op {
            op.retarget(config, 0)
        } else {
            let (op, out) = match d.plan {
                Plan::Read => Operation::read(me, config, 0, n),
                Plan::Write(v) => Operation::write(me, config, 0, n, v),
                Plan::Cas(expected, v) => Operation::compare_and_set(me, config, 0, n, expected, v),
            };
            d.op = Some(op);
            out
        };
        self.send_out(c, &set, out);
    }

    /// The growth or operation of client `c` ended in a move.
    fn moved(&mut self, c: usize, outcome: Outcome<u64>, current: Vec<u64>) {
        let client = &mut self.clients[c];
        let set = match outcome {
            Outcome::Pinned { set } => {
                client.universe.extend(set.iter().copied());
                set
            }
            Outcome::Moving { to } => {
                client.universe.extend(to.iter().copied());
                current
            }
            Outcome::Grown { set } => {
                self.grown += 1;
                set
            }
            o => panic!("not a move: {o:?}"),
        };
        let client = &mut self.clients[c];
        client.pin = Some(set.clone());
        self.proceed(c, set);
    }

    fn client_reply(&mut self, c: usize, from: u64, reply: Reply<u64>) {
        self.advance(c, |op| op.handle(from, reply));
    }

    /// Runs `step` on what client `c` waits for, and goes on if that ended
    /// it.
    fn advance(&mut self, c: usize, step: impl FnOnce(&mut Operation<u64>) -> Outgoing<u64>) {
        let Some(d) = &mut self.clients[c].running else {
            return;
        };
        let running = match &mut d.grow {
            Some(g) => g,
            None => match &mut d.op {
                Some(op) => op,
                None => return,
            },
        };
        let set = running.config().replicas().to_vec();
        let out = step(running);
        let outcome = running.outcome().cloned();
        // A growth that installs does so on the set it grew to.
        let now = running.config().replicas().to_vec();
        self.send_out(c, &now, out);
        match outcome {
            None => {}
            Some(o @ (Outcome::Pinned { .. } | Outcome::Moving { .. } | Outcome::Grown { .. })) => {
                let d = self.clients[c].running.as_mut().expect("running");
                if d.grow.take().is_some() {
                    self.longest = self.longest.max(self.now - d.growing.0);
                }
                self.moved(c, o, set);
            }
            Some(outcome) => self.ended(c, outcome),
        }
    }

    /// Drops a growth that waits for the workers of the new set, unless a
    /// replica sent the operation to it: the operation runs on the set as it
    /// is, and the next one grows it.
    fn give_up(&mut self, c: usize) {
        let Some(d) = &mut self.clients[c].running else {
            return;
        };
        let sent = d.op.as_ref().and_then(Operation::outcome);
        let moving = matches!(sent, Some(Outcome::Moving { .. }));
        if moving || !d.grow.as_ref().is_some_and(Operation::is_held_up) {
            return;
        }
        let config = d.grow.take().expect("a growth").config().clone();
        self.given_up += 1;
        self.run_on(c, config.replicas().to_vec(), config, None);
    }

    fn ended(&mut self, c: usize, outcome: Outcome<u64>) {
        let response = self.tick();
        if std::env::var("NOXERVE_SIM_LOG").is_ok() {
            let d = self.clients[c].running.as_ref().expect("running");
            eprintln!(
                "{} client {} op #{} [{}..{response}] ends {outcome:?}",
                self.now, self.clients[c].id, d.idx, self.history[d.idx].invoke
            );
        }
        self.ended += 1;
        let d = self.clients[c].running.take().expect("running");
        let h = &mut self.history[d.idx];
        if outcome != Outcome::Conflict {
            h.response = Some(response);
        }
        let last = &mut self.clients[c].last;
        match (outcome, &mut h.action) {
            (Outcome::Read { value, .. }, a) => {
                *a = Action::Read(value);
                *last = value;
            }
            (Outcome::Mismatch { value, .. }, Action::Cas { found, .. }) => {
                *found = Some(value);
                *last = value;
            }
            (Outcome::Swapped { .. }, Action::Cas { new, .. }) => *last = Some(*new),
            (Outcome::Written { .. }, Action::Write(v)) => *last = Some(*v),
            (Outcome::Conflict, _) => {}
            (o, a) => panic!("{o:?} ends {a:?}"),
        }
        if c == 0 && self.ended == 1 {
            // The key exists: the group grows, and the other clients start.
            let mut t = 50;
            for id in self.joined.len() as u64 + 1..=self.servers.len() as u64 {
                self.at(t, GrowEvent::Join(id));
                t += 100 + self.rng.below(400);
            }
            for other in 1..self.clients.len() {
                let at = self.rng.below(200);
                self.at(at, GrowEvent::Start(other));
            }
        }
        if self.clients[c].left > 0 {
            let think = self.rng.below(60);
            self.at(think, GrowEvent::Start(c));
        }
    }

    fn server_request(&mut self, to: u64, from: u64, set: Vec<u64>, request: Request<u64>) {
        let s = &mut self.servers[to as usize - 1];
        if !s.up {
            return;
        }
        if s.busy > self.now {
            let delay = s.busy - self.now;
            let again = GrowEvent::ToServer {
                to,
                from,
                set,
                request,
            };
            self.at(delay, again);
            return;
        }
        s.universe.extend(set.iter().copied());
        let reply = if s.catching_up.is_some() {
            RegisterReplica::<u64>::recovering(s.incarnation).handle(from, &set, request)
        } else {
            // A replica not pinned yet accepts only the set placement gives
            // over its own universe; the runtime library checks this before
            // it hands the request over. Growth's requests are exempt.
            let genesis = matches!(
                request,
                Request::Query { .. } | Request::Prepare { .. } | Request::Store { .. }
            );
            if genesis && s.replica.set().is_empty() {
                let agreed = placed(&self.rank, &s.universe, self.replicas.min(s.universe.len()));
                if agreed != set {
                    let id = request.id();
                    let reply = Reply {
                        id,
                        incarnation: s.incarnation,
                        recovered: s.replica.durable().recovered.clone(),
                        from: Vec::new(),
                        answer: Answer::Pinned { set: agreed },
                    };
                    self.reply(to, from, reply);
                    return;
                }
            }
            let s = &mut self.servers[to as usize - 1];
            let before = s.replica.durable().clone();
            let shown = format!("{request:?}");
            let reply = s.replica.handle(from, &set, request);
            if self.store.0 > 0 && s.replica.durable() != &before {
                s.busy = self.now + self.store.0 + self.rng.below(self.store.1 + 1);
            }
            if std::env::var("NOXERVE_SIM_LOG").is_ok() && s.replica.durable() != &before {
                let d = s.replica.durable();
                eprintln!(
                    "{} server {to} from {from} for {set:?}: {} -> {:?}; now set {:?} tag {:?} value {:?} moving {:?} sealed {:?}",
                    self.now,
                    short(&shown),
                    reply.answer,
                    d.set,
                    (d.tag.stamp.sequence, d.tag.writer, d.tag.op),
                    d.value,
                    d.moving,
                    d.sealed
                        .as_ref()
                        .map(|x| (x.to.clone(), x.value, x.adopted))
                );
            }
            self.widest = self.widest.max(s.replica.set().len());
            reply
        };
        self.reply(to, from, reply);
    }

    fn reply(&mut self, from: u64, to: u64, reply: Reply<u64>) {
        let event = match to.checked_sub(CLIENT_BASE) {
            Some(c) => GrowEvent::ToClient {
                to: c as usize,
                from,
                reply,
            },
            None => GrowEvent::ToRecovery { to, from, reply },
        };
        let stored = self.servers[from as usize - 1].busy;
        if stored > self.now {
            // The answer leaves once the change is stored.
            let delay = stored - self.now + 1 + self.rng.below(self.max_delay);
            self.at(delay, event);
            return;
        }
        self.send(event);
    }

    fn step(&mut self) -> bool {
        let Some(((time, _), event)) = self.queue.pop_first() else {
            return false;
        };
        self.now = time;
        match event {
            GrowEvent::Start(c) => self.start(c),
            GrowEvent::Crash(id) => self.servers[id as usize - 1].up = false,
            GrowEvent::Kill(c) => {
                let client = &mut self.clients[c];
                if self.killed.is_none()
                    && client.running.as_ref().is_some_and(|d| d.grow.is_some())
                {
                    client.running = None;
                    client.left = 0;
                    self.killed = Some(c);
                }
            }
            GrowEvent::ToServer {
                to,
                from,
                set,
                request,
            } => self.server_request(to, from, set, request),
            GrowEvent::ToClient { to, from, reply } => self.client_reply(to, from, reply),
            GrowEvent::Lose => self.lose(),
            GrowEvent::ToRecovery { to, from, reply } => {
                if let Some(r) = &mut self.servers[to as usize - 1].recovery {
                    let out = r.handle(from, reply);
                    let set = r.set().to_vec();
                    self.recover(to, set, out);
                }
            }
            GrowEvent::RecoverTimer(id) => {
                if let Some(r) = &self.servers[id as usize - 1].recovery {
                    let (set, out) = (r.set().to_vec(), r.resend());
                    self.recover(id, set, out);
                    self.at(self.resend_after, GrowEvent::RecoverTimer(id));
                }
            }
            GrowEvent::Join(id) => {
                let members: BTreeSet<u64> = self.joined.iter().copied().collect();
                self.joined.push(id);
                let s = &mut self.servers[id as usize - 1];
                s.up = true;
                s.universe = members.clone();
                s.universe.insert(id);
                if !self.skip_catch_up {
                    s.catching_up = Some((members, Default::default()));
                    // The listings may come late: clients may learn of the
                    // joiner first, and grow the key's set to it.
                    let after = self.rng.below(400);
                    self.at(after, GrowEvent::CatchUpTimer(id));
                }
                for c in 0..self.clients.len() {
                    let at = 1 + self.rng.below(300);
                    self.at(
                        at,
                        GrowEvent::Learn {
                            client: c,
                            server: id,
                        },
                    );
                }
            }
            GrowEvent::Learn { client, server } => {
                self.clients[client].universe.insert(server);
            }
            GrowEvent::CatchUpTimer(id) => {
                let s = &self.servers[id as usize - 1];
                if let Some((pending, _)) = &s.catching_up {
                    for &to in pending.clone().iter() {
                        self.send(GrowEvent::Keys { to, from: id });
                    }
                    self.at(self.resend_after, GrowEvent::CatchUpTimer(id));
                }
            }
            GrowEvent::Keys { to, from } => {
                let s = &mut self.servers[to as usize - 1];
                if s.up {
                    // Answering a joiner, the member learns it.
                    s.universe.insert(from);
                    let pin = (s.replica.set().to_vec(), s.replica.durable().from.clone());
                    let lost = s.lost || s.replica.is_recovering();
                    let pin = Listed { pin, lost };
                    // One that catches up holds no pin yet, and has answered
                    // nothing. One that lost its state names none either:
                    // two such do not wait for each other.
                    self.send(GrowEvent::KeysAnswer {
                        to: from,
                        from: to,
                        pin,
                    });
                }
            }
            GrowEvent::KeysAnswer { to, from, pin } => {
                let s = &mut self.servers[to as usize - 1];
                if let Some((pending, named)) = &mut s.catching_up
                    && pending.remove(&from)
                {
                    named.push((from, pin));
                    if pending.is_empty() {
                        let (_, named) = s.catching_up.take().expect("catching up");
                        let (pin, rivals) = known_set(to, s.lost, &named);
                        // The key's pin, learned before the joiner answers
                        // anything. A growth that added the joiner meanwhile
                        // owes it an install; another set it only names.
                        let (set, from) = pin;
                        // A key that nobody names was pinned nowhere: the
                        // replica starts empty.
                        let lost = std::mem::take(&mut s.lost) && !set.is_empty();
                        self.awaited += usize::from(set.contains(&to) && !lost);
                        s.replica = RegisterReplica::learned(to, &set, &from, lost, s.incarnation);
                        if lost {
                            rivals.iter().for_each(|set| s.replica.name(set));
                            let (r, out) = Recovery::start(to, &s.replica, s.incarnation);
                            let set = r.set().to_vec();
                            s.recovery = Some(r);
                            self.recover(to, set, out);
                            self.at(self.resend_after, GrowEvent::RecoverTimer(to));
                        }
                    }
                }
            }
            GrowEvent::ClientTimer { client, run } => {
                let Some(d) = &self.clients[client].running else {
                    return true;
                };
                if d.run != run {
                    return true;
                }
                self.advance(client, Operation::tick);
                self.give_up(client);
                self.arm(client);
            }
        }
        true
    }

    fn run(&mut self, until: u64) {
        while self.now < until && self.step() {}
    }

    fn all_done(&self) -> bool {
        self.history.len() == self.clients.len() * 8 && self.ended == self.history.len()
    }

    /// Whether every client that was not killed completed all it had to run.
    fn survivors_done(&self) -> bool {
        self.clients
            .iter()
            .all(|c| c.left == 0 && c.running.is_none())
            && self.ended + usize::from(self.killed.is_some()) == self.history.len()
    }

    /// Where every member stands, for a failure's message.
    fn dump(&self) -> String {
        let mut text = format!("rank {:?}, joined {:?}\n", self.rank, self.joined);
        for (i, s) in self.servers.iter().enumerate() {
            text += &format!(
                "server {}: up {}, catching up {:?}, universe {:?}, {:?}\n",
                i + 1,
                s.up,
                s.catching_up,
                s.universe,
                s.replica.durable()
            );
        }
        for c in &self.clients {
            text += &format!(
                "client {}: left {}, universe {:?}, pin {:?}, ",
                c.id, c.left, c.universe, c.pin
            );
            match &c.running {
                None => text += "idle\n",
                Some(d) => {
                    text += &format!(
                        "hops {}, grow {:?}, op {:?}\n",
                        d.hops,
                        d.grow
                            .as_ref()
                            .map(|g| (g.config().replicas().to_vec(), g.outcome().cloned())),
                        d.op.as_ref()
                            .map(|o| (o.config().replicas().to_vec(), o.outcome().cloned()))
                    )
                }
            }
        }
        text
    }
}

/// Runs a growing group for each seed of `NOXERVE_SIM_SEEDS` (default 300):
/// `first` workers use the key, then workers join up to `total`; every
/// history must be linearizable and every operation complete.
/// What a sweep of growth runs saw.
struct Swept {
    runs: usize,
    /// Growths completed.
    grown: usize,
    /// Runs in which a replica reached the declared replica count.
    full: usize,
    /// Joiners that a growth added before they caught up.
    awaited: usize,
    /// States lost, and growths given up for now.
    lost: usize,
    given_up: usize,
}

fn grow_sweep(first: usize, total: usize, replicas: usize, crash_one: bool) -> Swept {
    grow_sweep_with(first, total, replicas, crash_one, 0)
}

fn grow_sweep_with(
    first: usize,
    total: usize,
    replicas: usize,
    crash_one: bool,
    losses: usize,
) -> Swept {
    let seeds = std::env::var("NOXERVE_SIM_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let start: u64 = std::env::var("NOXERVE_SIM_FIRST")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut swept = Swept {
        runs: usize::try_from(seeds).expect("seeds"),
        grown: 0,
        full: 0,
        awaited: 0,
        lost: 0,
        given_up: 0,
    };
    for seed in start..start + seeds {
        let mut sim = GrowSim::new(seed, first, total, replicas, 3);
        if crash_one {
            // One worker that joined crashes, once every worker joined: the
            // grown set keeps a majority.
            let id = (first + 1 + sim.rng.below((total - first) as u64) as usize) as u64;
            let at = 2_000 + 500 * total as u64 + sim.rng.below(2_000);
            sim.at(at, GrowEvent::Crash(id));
        }
        if losses > 0 {
            sim.losses = losses;
            let at = sim.rng.below(1_500);
            sim.at(at, GrowEvent::Lose);
        }
        sim.run(2_000_000);
        assert!(
            sim.all_done(),
            "seed {seed}: an operation did not complete\n{}",
            sim.dump()
        );
        assert!(
            linearizable(&sim.history),
            "seed {seed}: not linearizable:\n{}",
            sim.history
                .iter()
                .map(|h| format!("{:?}..{:?} {:?}", h.invoke, h.response, h.action))
                .collect::<Vec<_>>()
                .join("\n")
        );
        swept.grown += sim.grown;
        swept.full += usize::from(sim.widest == replicas.min(total));
        swept.awaited += sim.awaited;
        swept.lost += sim.lost;
        swept.given_up += sim.given_up;
    }
    eprintln!(
        "{first} to {total}: {} growths, {} of {} runs reached the replica count, \
         {} joiners awaited an install, {} states were lost, {} growths given up",
        swept.grown, swept.full, swept.runs, swept.awaited, swept.lost, swept.given_up
    );
    swept
}

#[test]
fn a_key_used_alone_grows_to_three_and_stays_linearizable() {
    let swept = grow_sweep(1, 3, 3, false);
    assert_eq!(swept.full, swept.runs);
    assert!(swept.awaited > 0);
}

#[test]
fn a_key_used_by_two_grows_to_five_and_stays_linearizable() {
    let swept = grow_sweep(2, 5, 5, false);
    assert_eq!(swept.full, swept.runs);
    assert!(swept.awaited > 0);
}

#[test]
fn a_grown_set_survives_a_crashed_joiner() {
    grow_sweep(1, 3, 3, true);
    grow_sweep(2, 5, 5, true);
}

/// Workers lose their state one after another while the group grows, each
/// as soon as every set in use can spare it.
#[test]
fn a_growing_set_survives_states_lost_one_after_another() {
    for (first, total) in [(1, 3), (2, 5), (3, 5)] {
        let swept = grow_sweep_with(first, total, total, false, 12);
        assert!(swept.lost > 4 * swept.runs, "{}", swept.lost);
        assert!(swept.grown > 0);
    }
}

/// What a sweep of runs with slow stores saw.
#[derive(Debug, Default)]
struct Slow {
    /// Runs with an operation that never completed.
    stuck: usize,
    /// Runs in which a client was killed during a growth.
    killed: usize,
    /// The longest growth, in ms, and the most ballots one took.
    longest: u64,
    ballots: usize,
}

/// A group whose replicas take 100 to 500 ms to store a change, in the
/// runtime library's times: a link delivers within 5 ms, and a client ticks
/// every 300 ms.
fn slow_stores(first: usize, total: usize, clients: usize, set: impl Fn(&mut GrowSim)) -> Slow {
    let mut seen = Slow::default();
    for seed in 0..200 {
        let mut sim = GrowSim::new(seed, first, total, total, clients);
        sim.loss = 0;
        sim.max_delay = 5;
        sim.resend_after = 300;
        sim.store = (100, 400);
        set(&mut sim);
        sim.run(300_000);
        assert!(linearizable(&sim.history), "seed {seed}");
        if !sim.survivors_done() {
            if seen.stuck == 0 {
                eprintln!("seed {seed} is stuck:\n{}", sim.dump());
            }
            seen.stuck += 1;
        }
        seen.killed += usize::from(sim.killed.is_some());
        seen.longest = seen.longest.max(sim.longest);
        seen.ballots = seen.ballots.max(sim.ballots);
    }
    eprintln!("{first} to {total}, {clients} clients: {seen:?}");
    seen
}

/// Growths that several clients run at once end, also when every store is
/// slow, and when the client that runs one of them is gone for good at any
/// step of it.
#[test]
fn growths_at_once_end_with_slow_stores() {
    for (first, total) in [(1, 3), (2, 3), (3, 5)] {
        for clients in [2, 3] {
            let seen = slow_stores(first, total, clients, |_| {});
            assert_eq!(seen.stuck, 0);
            // The deadline of an operation in the runtime library.
            assert!(seen.longest < 5_000, "{seen:?}");
            let seen = slow_stores(first, total, clients, |s| s.kill = true);
            assert_eq!(seen.stuck, 0);
            assert!(seen.killed > 50, "{seen:?}");
        }
    }
}

/// Without the catch-up, a joiner accepts the set placement gives over the
/// grown group, and a quorum of joiners answers without the replica that
/// holds the key: the checker must find reads that miss completed writes.
#[test]
fn joiners_that_skip_the_catch_up_break_linearizability() {
    let broken = (0..200).any(|seed| {
        let mut sim = GrowSim::new(seed, 1, 3, 3, 3);
        sim.skip_catch_up = true;
        sim.run(2_000_000);
        !linearizable(&sim.history)
    });
    assert!(
        broken,
        "the simulation does not find the bug it guards against"
    );
}
