//! A seeded simulation bus over the core of many workers.
//!
//! One seed decides everything: each worker's pace, the delay, loss and
//! duplication of every membership message and pin listing, when each
//! worker starts, and which worker crashes when and restarts in a new
//! incarnation. Nothing reads a clock: the bus keeps
//! a queue of events in its own time and hands each to a core, which takes
//! ticks and messages only. Every step of every core is recorded, so two
//! runs of one seed compare line by line.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::{Machine, Recorded};
use noxerve_membership::{Config, Membership, Message, Meta};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};

use super::pins::{self, Object, Pins};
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
    /// Worker `from` asks `to` which voter set it uses, as listing `id`.
    PinQuery {
        from: WorkerId,
        to: WorkerId,
        id: u64,
    },
    /// Worker `from` answers listing `id` of `to` with the set it uses.
    PinAnswer {
        from: WorkerId,
        to: WorkerId,
        id: u64,
        set: Vec<WorkerId>,
    },
    /// Worker `id` starts, joining worker 1, or starting the group if it
    /// is worker 1.
    Start(WorkerId),
    Crash(WorkerId),
    Restart(WorkerId),
}

struct Worker {
    core: Recorded<Core>,
    incarnation: u64,
    /// The ticks between two of its pacer's ticks, in bus time.
    pace: u64,
    up: bool,
    /// The one object whose set the bus pins, as a hold's voters: the set
    /// this worker uses, kept across restarts as a voter's pin is.
    chosen: Option<Vec<WorkerId>>,
    /// The universe it stored, and whether it still catches up, kept
    /// across restarts as the data directory keeps them.
    stored: Vec<WorkerId>,
    catching_up: bool,
}

/// The one object the growth runs pin a set for.
const HOLD: &str = "h";

/// The voters placement gives over `base`: the first `min(5, n)`, made
/// odd, by a score of each worker alone, as rendezvous placement ranks.
fn placed(base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let mut ranked: Vec<WorkerId> = base.iter().copied().collect();
    ranked.sort_by_key(|&w| Rng(w ^ 0x5EED).next());
    let k = base.len().clamp(1, 5);
    let k = if k.is_multiple_of(2) { k - 1 } else { k };
    let mut set: Vec<WorkerId> = ranked.into_iter().take(k).collect();
    set.sort_unstable();
    set
}

fn core(id: WorkerId, incarnation: u64) -> Core {
    let membership = Membership::new(
        id,
        addr(id),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"core bus"), id, incarnation),
    );
    Core {
        links: links::LinksMachine::default(),
        view: Some(ViewMachine::new(membership, None)),
        pins: Some(Pins::new(id, incarnation)),
    }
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
    /// Joiners do not catch up, as before the `pins` rule: a planted bug.
    skip_catch_up: bool,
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
            skip_catch_up: false,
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
                    chosen: None,
                    stored: Vec::new(),
                    catching_up: false,
                },
            );
            let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
            bus.input(id, Input::View(view::Input::Join(seeds)));
            let first = bus.rng.below(pace) + 1;
            bus.at(first, Event::Tick(id));
        }
        bus
    }

    /// A group that grows: worker 1 starts alone and pins the set of the
    /// one object; workers `2..=n` start later, each at a time the seed
    /// picks, two of them often at once, and join it.
    pub(crate) fn growth(seed: u64, n: u64, calm: u64, skip_catch_up: bool) -> Self {
        let mut bus = Bus {
            rng: Rng(seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            workers: BTreeMap::new(),
            calm,
            log: Vec::new(),
            skip_catch_up,
        };
        for id in 1..=n {
            let pace = 1 + bus.rng.below(3);
            bus.workers.insert(
                id,
                Worker {
                    core: Recorded::new(core(id, 1)),
                    incarnation: 1,
                    pace,
                    up: false,
                    chosen: None,
                    stored: Vec::new(),
                    catching_up: id != 1,
                },
            );
            let start = if id == 1 { 0 } else { 500 + bus.rng.below(800) };
            bus.at(start, Event::Start(id));
        }
        bus
    }

    /// Starts worker `id`: as a worker that starts without state, it
    /// catches up on the pins of the universe it knows, which is the
    /// worker it joins; then it joins.
    fn start(&mut self, id: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        w.up = true;
        let (stored, catching_up) = (w.stored.clone(), w.catching_up && !self.skip_catch_up);
        let pace = w.pace;
        if let Some(p) = w.core.machine.pins.as_mut() {
            p.restore(stored, catching_up);
        }
        let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
        if id != 1 {
            self.input(id, Input::Pins(pins::Input::Seen(vec![1])));
        }
        if catching_up {
            self.input(
                id,
                Input::Pins(pins::Input::CatchUp(vec![Object::Hold(HOLD.into())])),
            );
        }
        self.input(id, Input::View(view::Input::Join(seeds)));
        let first = self.rng.below(pace) + 1;
        self.at(first, Event::Tick(id));
    }

    /// The set each worker that started uses for the one object.
    pub(crate) fn chosen(&self) -> BTreeMap<WorkerId, Option<Vec<WorkerId>>> {
        self.workers
            .iter()
            .filter(|(_, w)| w.up)
            .map(|(&id, w)| (id, w.chosen.clone()))
            .collect()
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
            match o {
                Output::View(view::Output::Send {
                    to,
                    addr: a,
                    via,
                    message,
                }) => self.send(id, to, a, via, message),
                Output::Pins(o) => self.pins(id, o),
                _ => {}
            }
        }
    }

    /// Carries out what worker `id`'s `pins` machine gave, as a worker's
    /// driver and its hold do.
    fn pins(&mut self, id: WorkerId, o: pins::Output) {
        match o {
            pins::Output::Store(universe) => {
                self.workers.get_mut(&id).expect("a worker").stored = universe;
            }
            pins::Output::Ask {
                id: listing, to, ..
            } => {
                if self.lost() {
                    return;
                }
                let delay = 1 + self.rng.below(30);
                self.at(
                    delay,
                    Event::PinQuery {
                        from: id,
                        to,
                        id: listing,
                    },
                );
            }
            // The voter takes the set most named, then the worker has
            // caught up.
            pins::Output::Learned(_) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                let named = w.core.machine.pins.as_ref().expect("pins").named(HOLD);
                let mut counts: BTreeMap<Vec<WorkerId>, usize> = BTreeMap::new();
                for (_, set) in named {
                    *counts.entry(set.clone()).or_default() += 1;
                }
                if w.chosen.is_none()
                    && let Some((set, _)) = counts.into_iter().max_by_key(|(_, n)| *n)
                {
                    w.chosen = Some(set);
                }
                w.catching_up = false;
                self.input(id, Input::Pins(pins::Input::Stored));
            }
            // Settled with no set: it places one over its universe, and
            // pins it, as the first worker's voter pins the set it grants
            // itself.
            pins::Output::Settled => {
                let w = self.workers.get_mut(&id).expect("a worker");
                if w.chosen.is_none() {
                    let base = w.core.machine.pins.as_ref().expect("pins").base(&[]);
                    w.chosen = Some(placed(&base));
                }
            }
            pins::Output::Grown => {}
        }
    }

    /// Whether the bus loses the message it sends now.
    fn lost(&mut self) -> bool {
        self.now < self.calm && self.rng.chance(50)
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
            Event::PinQuery { from, to, id } => {
                if !self.workers[&to].up {
                    return;
                }
                // The asker is in the universe before the answer is read.
                self.input(to, Input::Pins(pins::Input::Seen(vec![from])));
                let set = self.workers[&to].chosen.clone().unwrap_or_default();
                if self.lost() {
                    return;
                }
                let delay = 1 + self.rng.below(30);
                self.at(
                    delay,
                    Event::PinAnswer {
                        from: to,
                        to: from,
                        id,
                        set,
                    },
                );
            }
            Event::PinAnswer { from, to, id, set } => {
                if self.workers[&to].up {
                    self.input(
                        to,
                        Input::Pins(pins::Input::Listed {
                            id,
                            from,
                            object: Object::Hold(HOLD.into()),
                            pins: vec![(Vec::new(), pins::PinnedSet::first(set))],
                            complete: true,
                        }),
                    );
                }
            }
            Event::Start(id) => self.start(id),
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
                let (stored, catching_up) = (w.stored.clone(), w.catching_up);
                if let Some(p) = w.core.machine.pins.as_mut() {
                    p.restore(stored, catching_up && !self.skip_catch_up);
                }
                if catching_up && !self.skip_catch_up {
                    self.input(
                        id,
                        Input::Pins(pins::Input::CatchUp(vec![Object::Hold(HOLD.into())])),
                    );
                }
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

/// Runs of growth from one worker to `n`, with `skip_catch_up` planted or
/// not; gives, per seed, the workers whose set is not the first worker's.
fn grown(seeds: std::ops::Range<u64>, n: u64, skip_catch_up: bool) -> Vec<(u64, String)> {
    let mut wrong = Vec::new();
    for seed in seeds {
        let mut bus = Bus::growth(seed, n, 4_000, skip_catch_up);
        bus.run(4_000 + 3 * 20 * view::ROUND_TICKS);
        let chosen = bus.chosen();
        let first = chosen[&1].clone();
        assert_eq!(
            first,
            Some(vec![1]),
            "seed {seed}: the first worker pins itself"
        );
        let off: Vec<_> = chosen.iter().filter(|(_, c)| **c != first).collect();
        if !off.is_empty() {
            wrong.push((seed, format!("{off:?}")));
        }
    }
    wrong
}

/// A group grows from one worker to three, and to five, through lost,
/// duplicated and delayed messages and joiners that crash and restart:
/// every worker uses the set the first worker pinned alone, and none
/// places one of its own over the universe it has seen.
#[test]
fn a_group_that_grows_keeps_the_set_its_first_worker_pinned() {
    assert_eq!(grown(0..40, 3, false), []);
    assert_eq!(grown(40..60, 5, false), []);
}

/// Joiners that settle without catching up place a set of their own over
/// the workers they have seen, which is not the first worker's.
#[test]
fn joiners_that_skip_the_catch_up_place_sets_of_their_own() {
    assert!(!grown(0..40, 3, true).is_empty());
}

#[test]
fn one_seed_gives_one_trace_of_a_growth() {
    for seed in 0..3 {
        let run = || {
            let mut bus = Bus::growth(seed, 3, 4_000, false);
            bus.run(8_000);
            bus.trace()
        };
        assert_eq!(run(), run(), "seed {seed}");
    }
}
