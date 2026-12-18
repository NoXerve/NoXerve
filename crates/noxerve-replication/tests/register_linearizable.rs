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

#[path = "register_linearizable/growing.rs"]
mod growing;
#[path = "register_linearizable/growths.rs"]
mod growths;
