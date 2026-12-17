//! A seeded simulation bus over the core of many workers.
//!
//! One seed decides everything: each worker's pace, the delay, loss and
//! duplication of every membership message, and which worker crashes when
//! and restarts in a new incarnation. Nothing reads a clock: the bus keeps
//! a queue of events in its own time and hands each to a core, which takes
//! ticks and messages only. Every step of every core is recorded, so two
//! runs of one seed compare line by line.

use std::collections::BTreeMap;

use noxerve_machine::{Machine, Recorded};
use noxerve_membership::{Config, Membership, Message, Meta};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};

use super::view::{self, ViewMachine};
use super::{Core, Input, Output, links};

fn addr(id: WorkerId) -> String {
    format!("quic://10.0.0.{id}:43100")
}

/// SplitMix64, for the bus's own choices only.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }
}

#[derive(Debug)]
enum Event {
    Tick(WorkerId),
    Deliver {
        from: WorkerId,
        to: WorkerId,
        message: Message,
    },
    Crash(WorkerId),
    Restart(WorkerId),
}

struct Worker {
    core: Recorded<Core>,
    incarnation: u64,
    /// The ticks between two of its pacer's ticks, in bus time.
    pace: u64,
    up: bool,
}

fn core(id: WorkerId, incarnation: u64) -> Core {
    let membership = Membership::new(
        id,
        addr(id),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"core bus"), id, incarnation),
    );
    let mut core = Core::new(super::calls::Calls::new(
        DrawKey::derive(b"core bus"),
        Default::default(),
    ));
    core.view = Some(ViewMachine::new(membership, None));
    core
}

/// The bus. See the module documentation.
pub(crate) struct Bus {
    rng: Rng,
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), Event>,
    workers: BTreeMap<WorkerId, Worker>,
    /// Faults happen before this time; after it, every worker is up and
    /// nothing is lost.
    calm: u64,
    /// One line per event, in order, besides each core's own lines.
    log: Vec<String>,
}

impl Bus {
    pub(crate) fn new(seed: u64, n: u64, calm: u64) -> Self {
        let mut bus = Bus {
            rng: Rng(seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            workers: BTreeMap::new(),
            calm,
            log: Vec::new(),
        };
        for id in 1..=n {
            let pace = 1 + bus.rng.below(3);
            bus.workers.insert(
                id,
                Worker {
                    core: Recorded::new(core(id, 1)),
                    incarnation: 1,
                    pace,
                    up: true,
                },
            );
            let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
            bus.input(id, Input::View(view::Input::Join(seeds)));
            let first = bus.rng.below(pace) + 1;
            bus.at(first, Event::Tick(id));
        }
        bus
    }

    fn at(&mut self, after: u64, event: Event) {
        self.seq += 1;
        self.queue.insert((self.now + after, self.seq), event);
    }

    /// Feeds `input` to worker `id`'s core and carries out what it gives.
    fn input(&mut self, id: WorkerId, input: Input) {
        let mut out = Vec::new();
        self.workers
            .get_mut(&id)
            .expect("a worker")
            .core
            .step(input, &mut out);
        for o in out {
            if let Output::View(view::Output::Send {
                to,
                addr: a,
                via,
                message,
            }) = o
            {
                self.send(id, to, a, via, message);
            }
        }
    }

    fn send(
        &mut self,
        from: WorkerId,
        to: Option<WorkerId>,
        a: Option<String>,
        via: Option<u64>,
        message: Message,
    ) {
        let by_addr = a
            .as_deref()
            .and_then(|a| self.workers.keys().copied().find(|&w| addr(w) == a));
        let Some(to) = to.or(by_addr).or(via) else {
            return;
        };
        // A send to an address dials it first, through the links gate.
        if let Some(a) = a {
            let mut out = Vec::new();
            let w = self.workers.get_mut(&from).expect("a worker");
            w.core
                .step(Input::Links(links::Input::Dial(a.clone())), &mut out);
            if !matches!(out[..], [Output::Links(links::Output::Dial(_))]) {
                return;
            }
            let opened = self.workers.get(&to).is_some_and(|w| w.up);
            let result = if opened {
                links::Input::Opened(a)
            } else {
                links::Input::Failed(a)
            };
            self.workers
                .get_mut(&from)
                .expect("a worker")
                .core
                .step(Input::Links(result), &mut Vec::new());
            if !opened {
                return;
            }
        }
        let faulty = self.now < self.calm;
        if faulty && self.rng.chance(50) {
            return;
        }
        let copies = if faulty && self.rng.chance(20) { 2 } else { 1 };
        for _ in 0..copies {
            let delay = 1 + self.rng.below(30);
            self.at(
                delay,
                Event::Deliver {
                    from,
                    to,
                    message: message.clone(),
                },
            );
        }
    }

    fn handle(&mut self, event: Event) {
        self.log.push(format!("{} {event:?}", self.now));
        match event {
            Event::Tick(id) => {
                let w = &self.workers[&id];
                let (up, pace) = (w.up, w.pace);
                if up {
                    self.input(id, Input::Tick);
                }
                self.at(pace, Event::Tick(id));
                if self.now < self.calm && up && id != 1 && self.rng.chance(1) {
                    self.at(0, Event::Crash(id));
                }
            }
            Event::Deliver { from, to, message } => {
                if self.workers[&to].up {
                    self.input(
                        to,
                        Input::View(view::Input::Receive {
                            from,
                            link: from,
                            message,
                        }),
                    );
                }
            }
            Event::Crash(id) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                if w.up {
                    w.up = false;
                    let after = 50 + self.rng.below(500);
                    self.at(after, Event::Restart(id));
                }
            }
            Event::Restart(id) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                w.incarnation += 1;
                w.up = true;
                // A new start: a fresh core, its lines kept after the
                // earlier start's.
                let lines = std::mem::take(&mut w.core.lines);
                w.core = Recorded::new(core(id, w.incarnation));
                w.core.lines = lines;
                self.input(id, Input::View(view::Input::Join(vec![addr(1)])));
            }
        }
    }

    /// Runs until bus time `end`.
    pub(crate) fn run(&mut self, end: u64) {
        while let Some(entry) = self.queue.first_entry() {
            if entry.key().0 > end {
                break;
            }
            let ((t, _), event) = entry.remove_entry();
            self.now = t;
            self.handle(event);
        }
        self.now = end;
    }

    /// Everything that happened: the bus's events, then each core's steps.
    pub(crate) fn trace(&self) -> Vec<String> {
        let mut lines = self.log.clone();
        for (id, w) in &self.workers {
            lines.extend(w.core.lines.iter().map(|l| format!("{id}: {l}")));
        }
        lines
    }

    /// The members of each worker's view.
    pub(crate) fn views(&self) -> BTreeMap<WorkerId, Vec<WorkerId>> {
        self.workers
            .iter()
            .map(|(&id, w)| {
                let m = w.core.machine.view.as_ref().expect("a view").membership();
                (id, m.view().members().to_vec())
            })
            .collect()
    }
}

#[test]
fn one_seed_gives_one_trace_of_every_step_of_every_core() {
    for seed in 0..6 {
        let run = || {
            let mut bus = Bus::new(seed, 5, 20_000);
            bus.run(25_000);
            bus.trace()
        };
        let (a, b) = (run(), run());
        assert!(a.len() > 10_000, "seed {seed}: {} lines", a.len());
        if let Some(i) = (0..a.len().min(b.len())).find(|&i| a[i] != b[i]) {
            panic!("seed {seed}: line {i} differs:\n{}\n{}", a[i], b[i]);
        }
        assert_eq!(a.len(), b.len(), "seed {seed}");
    }
}

#[test]
fn after_the_faults_every_view_holds_every_worker() {
    for seed in 0..6 {
        let mut bus = Bus::new(seed, 5, 20_000);
        // Fifty membership rounds of calm, at the slowest pace.
        bus.run(20_000 + 3 * 50 * view::ROUND_TICKS);
        for (id, members) in bus.views() {
            assert_eq!(members, [1, 2, 3, 4, 5], "seed {seed}: worker {id}");
        }
    }
}
