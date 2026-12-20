//! R10 law 7, fairness: workers that never stop starting operations on one
//! epoch counter, over a network that delays and reorders messages, but
//! loses none. Every operation completes, however slow its worker is, and
//! only a bounded number of operations that started after it complete before
//! it.
//!
//! `measured_contention` prints what contention costs for 1, 3, 30 and 300
//! workers.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::epoch::{
    Claim, Epoch, EpochClient, EpochOp, EpochOutcome, EpochReplica, EpochReply, EpochRequest,
};
use noxerve_replication::register::Config;

/// The microseconds between two rounds of a worker's loop.
const TICK: u64 = 100_000;

/// A seeded generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo)
    }
}

/// What a run does.
#[derive(Clone, Copy, Debug)]
struct Load {
    /// Replicas 1 to `replicas`, all up.
    replicas: usize,
    /// The contending workers, 101 and up.
    workers: usize,
    /// Messages in a thousand that take up to 400 ms instead of 5.
    slow: u64,
    /// The longest pause of a worker between two operations.
    think: u64,
    /// The first worker is far away: its messages take 50 to 300 ms.
    far: bool,
    /// The first worker stops for good once its operation claims the
    /// counter: the claim that goes first is nobody's.
    stops: bool,
    /// Only increments, or reads and compare-and-sets too.
    mixed: bool,
}

#[derive(Clone, Debug)]
enum Event {
    Request(usize, usize, EpochRequest),
    Reply(usize, usize, EpochReply),
    Start(usize),
    Tick(usize, u64),
}

/// One operation that completed.
#[derive(Clone, Copy, Debug)]
struct Done {
    worker: usize,
    took: u64,
    /// Operations that started after it and completed before it.
    passes: usize,
    bids: u64,
}

/// What a run measured.
#[derive(Debug, Default)]
struct Measured {
    done: Vec<Done>,
    messages: u64,
    /// The operations still running at the end.
    open: Vec<Running>,
    end: u64,
}

/// An operation that runs.
#[derive(Clone, Debug)]
struct Running {
    worker: usize,
    op: EpochOp,
    started: u64,
    passes: usize,
}

struct Run {
    load: Load,
    rng: Rng,
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), Event>,
    replicas: Vec<EpochReplica>,
    clients: Vec<EpochClient>,
    running: Vec<Option<Running>>,
    /// The first worker stopped.
    stopped: bool,
    seen: Vec<Epoch>,
    measured: Measured,
}

impl Run {
    fn new(load: Load, seed: u64) -> Self {
        let config = Config::majority(1..=load.replicas as WorkerId).unwrap();
        let mut run = Self {
            load,
            rng: Rng(seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            replicas: vec![EpochReplica::new(1); load.replicas],
            clients: (0..load.workers)
                .map(|w| EpochClient::new(101 + w as WorkerId, 1, config.clone()))
                .collect(),
            running: vec![None; load.workers],
            stopped: false,
            seen: vec![Default::default(); load.workers],
            measured: Measured::default(),
        };
        for w in 0..load.workers {
            run.at(0, Event::Start(w));
        }
        run
    }

    fn at(&mut self, t: u64, e: Event) {
        self.seq += 1;
        self.queue.insert((t, self.seq), e);
    }

    fn send(&mut self, e: Event) {
        let (Event::Request(w, ..) | Event::Reply(_, w, _)) = e else {
            unreachable!("only messages travel")
        };
        self.measured.messages += 1;
        let delay = if self.load.far && w == 0 {
            self.rng.range(50_000, 300_000)
        } else if self.rng.range(0, 1000) < self.load.slow {
            self.rng.range(200, 400_000)
        } else {
            self.rng.range(200, 5_000)
        };
        self.at(self.now + delay, e);
    }

    fn requests(&mut self, w: usize, out: Vec<(WorkerId, EpochRequest)>) {
        for (to, r) in out {
            if let EpochRequest::Prepare {
                ballot,
                since,
                bids,
                ..
            } = r
            {
                let claim = Claim {
                    ballot,
                    since,
                    bids,
                };
                assert!(claim.is_possible(), "{claim:?}");
            }
            self.send(Event::Request(w, to as usize - 1, r));
        }
    }

    /// Runs until `ends`.
    fn run(mut self, ends: impl Fn(&Self) -> bool) -> Measured {
        while !ends(&self) {
            let ((t, _), e) = self.queue.pop_first().expect("workers never stop");
            self.now = t;
            self.step(e);
        }
        self.measured.end = self.now;
        self.measured.open = self.running.into_iter().flatten().collect();
        self.measured
    }

    fn step(&mut self, e: Event) {
        match e {
            Event::Start(0) | Event::Tick(0, _) | Event::Reply(_, 0, _) if self.stopped => {}
            Event::Start(w) => {
                let kind = if self.load.mixed {
                    self.rng.range(0, 3)
                } else {
                    0
                };
                let (op, out) = match kind {
                    0 => self.clients[w].increment(),
                    1 => self.clients[w].read(),
                    _ => self.clients[w].advance_if(self.seen[w]),
                };
                let id = op.id().op;
                self.running[w] = Some(Running {
                    worker: w,
                    op,
                    started: self.now,
                    passes: 0,
                });
                self.requests(w, out);
                self.at(self.now + TICK, Event::Tick(w, id));
            }
            Event::Tick(w, id) => {
                let Some(r) = self.running[w].as_mut().filter(|r| r.op.id().op == id) else {
                    return;
                };
                let out = r.op.tick();
                self.requests(w, out);
                self.at(self.now + TICK, Event::Tick(w, id));
            }
            Event::Request(w, r, request) => {
                let reply = self.replicas[r].handle(101 + w as WorkerId, request);
                self.send(Event::Reply(r, w, reply));
            }
            Event::Reply(r, w, reply) => {
                let Some(running) = &mut self.running[w] else {
                    return;
                };
                let out = running.op.handle(r as WorkerId + 1, reply);
                let outcome = running.op.outcome();
                self.stopped |= self.load.stops && w == 0 && running.op.bids() > 1;
                self.requests(w, out);
                let Some(outcome) = outcome else { return };
                if let EpochOutcome::Read(e)
                | EpochOutcome::Incremented(e)
                | EpochOutcome::Swapped(e)
                | EpochOutcome::Mismatch(e) = outcome
                {
                    self.seen[w] = self.seen[w].max(e);
                }
                let done = self.running[w].take().expect("it runs");
                for r in self.running.iter_mut().flatten() {
                    r.passes += usize::from(r.started < done.started);
                }
                self.measured.done.push(Done {
                    worker: w,
                    took: self.now - done.started,
                    passes: done.passes,
                    bids: done.op.bids(),
                });
                let next = self.now + self.rng.range(0, self.load.think + 1);
                self.at(next, Event::Start(w));
            }
        }
    }
}

/// Slow and fast networks, small and large groups, with and without a worker
/// far away.
fn load(seed: u64) -> Load {
    Load {
        replicas: if seed.is_multiple_of(2) { 3 } else { 5 },
        workers: [2, 3, 5, 8, 20][seed as usize % 5],
        slow: [0, 30, 200][seed as usize % 3],
        think: if seed % 4 < 2 { 0 } else { 50_000 },
        far: seed % 8 < 4,
        stops: seed % 11 < 3,
        mixed: seed % 7 < 3,
    }
}

/// How often an operation may be passed: twice the most that a thousand
/// seeds showed. Many more pass one of a worker far away, since they run
/// while its messages travel.
fn most_passes(load: Load) -> usize {
    if load.far {
        250 + 100 * load.workers
    } else {
        16 + 8 * load.workers
    }
}

/// Every worker that does not stop completes one operation after the other,
/// and none is passed more often than its bound.
#[test]
fn every_operation_completes_under_endless_contention() {
    for seed in 0..48 {
        let load = load(seed);
        let most = most_passes(load);
        let m = Run::new(load, seed).run(|run| {
            let mut runs = run.running.iter().flatten();
            let passed = runs.any(|r| r.passes > most && !(run.stopped && r.worker == 0));
            let done = |w| run.measured.done.iter().filter(|d| d.worker == w).count();
            passed
                || (run.measured.done.len().is_multiple_of(64)
                    && (0..load.workers).all(|w| done(w) >= 5 || (run.stopped && w == 0)))
        });
        for r in m.open.iter().filter(|r| !(load.stops && r.worker == 0)) {
            assert!(
                r.passes <= most,
                "seed {seed}, {load:?}: {} operations passed one of worker {} in {} rounds",
                r.passes,
                r.worker,
                r.op.bids(),
            );
        }
    }
}

/// Prints what contention costs.
#[test]
#[ignore = "a measurement"]
fn measured_contention() {
    for (replicas, mixed, stops) in [
        (3, false, false),
        (3, false, true),
        (5, false, false),
        (3, true, false),
    ] {
        for (workers, ops) in [(1, 600), (3, 200), (30, 40), (300, 10)] {
            let load = Load {
                replicas,
                workers,
                slow: 30,
                think: 50_000,
                far: false,
                stops,
                mixed,
            };
            let m = Run::new(load, 1).run(|run| run.measured.done.len() >= ops * workers);
            let n = m.done.len();
            let mut took: Vec<u64> = m.done.iter().map(|d| d.took).collect();
            took.sort_unstable();
            let passes = m.done.iter().map(|d| d.passes);
            let open = || m.open.iter().filter(|r| !(stops && r.worker == 0));
            let passes = passes.chain(open().map(|r| r.passes)).max();
            let bids = m.done.iter().map(|d| d.bids);
            let bids = bids.chain(open().map(|r| r.op.bids())).max();
            let waits = open().map(|r| m.end - r.started).max();
            println!(
                "{replicas} replicas, {workers} workers, {}{}: {:.1} messages and {:.1} ms per \
                 operation, passed {} times at most, {} rounds at most, {} ms in the middle, \
                 {} ms at most, one still running after {} ms",
                if mixed { "mixed" } else { "increments" },
                if stops { ", the first one stops" } else { "" },
                m.messages as f64 / n as f64,
                m.end as f64 / n as f64 / 1000.0,
                passes.unwrap(),
                bids.unwrap(),
                took[n / 2] / 1000,
                took[n - 1] / 1000,
                waits.unwrap_or(0) / 1000,
            );
        }
    }
}
