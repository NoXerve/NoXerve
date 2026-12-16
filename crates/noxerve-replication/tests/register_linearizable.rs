//! Runs the register in a deterministic simulated network (random delays,
//! loss, duplication, crashed replicas, concurrent clients, epoch changes)
//! and checks every history for linearizability and every operation for
//! completion.

use std::collections::{BTreeMap, HashSet};

use noxerve_replication::register::{
    Config, Operation, Outcome, RegisterClient, RegisterReplica, Reply, Request,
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
        .filter(|o| o.response.is_some() || matches!(o.action, Action::Write(_)))
        .collect();
    assert!(ops.len() <= 128, "history too long for the checker");
    let mut seen = HashSet::new();
    search(&ops, 0, None, &mut seen)
}

fn search(
    ops: &[HistOp],
    done: u128,
    value: Option<u64>,
    seen: &mut HashSet<(u128, Option<u64>)>,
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
                .map(|_| (RegisterReplica::new(), true))
                .collect(),
            clients: (0..s.clients)
                .map(|i| Client {
                    client: RegisterClient::new(CLIENT_BASE + i as u64, config.clone(), 1),
                    running: None,
                    left: s.ops_per_client,
                })
                .collect(),
            history: Vec::new(),
            order: 0,
            next_value: 1,
            fenced: 0,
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
        let write = self.rng.percent(50);
        let client = &mut self.clients[c];
        client.left -= 1;
        let ((op, out), action) = if write {
            let v = self.next_value;
            self.next_value += 1;
            (client.client.write(v), Action::Write(v))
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
                    let reply = replica.handle(request);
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
                    let h = &mut self.history[idx];
                    h.response = Some(response);
                    if let Outcome::Read { value, .. } = outcome {
                        h.action = Action::Read(value);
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
                if let Some((running, _)) = &self.clients[client].running
                    && running.id().op == op
                {
                    let out = running.resend();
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
            && self.history.iter().all(|h| h.response.is_some())
    }
}

#[test]
fn linearizable_and_live_with_a_minority_crashed() {
    // More seeds: NOXERVE_SIM_SEEDS=10000 cargo test ...
    let seeds = std::env::var("NOXERVE_SIM_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let mut fenced = 0;
    for seed in 0..seeds {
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
        fenced += sim.fenced;
    }
    assert!(fenced > 0, "no operation was ever fenced");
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
        },
    );
    sim.replicas[0].1 = false;
    sim.replicas[2].1 = false;
    sim.run(20_000);
    assert!(sim.history.iter().all(|h| h.response.is_none()));
    // Safety holds all the same.
    assert!(linearizable(&sim.history));
}
