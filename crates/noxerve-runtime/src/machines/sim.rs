//! A seeded simulation bus over the core of many workers.
//!
//! One seed decides everything: each worker's pace, the delay, loss and
//! duplication of every message, when each worker starts in the runs of a
//! group that grows, which worker crashes when and restarts in a new
//! incarnation, the calls the workers make and the failures of the
//! register their effect records live in. Nothing reads a clock: the bus
//! keeps a queue of events in its own time and hands each to a core, which
//! takes ticks, messages and what came of what it asked for only. The bus
//! is the driver of every worker: it carries the frames, keeps the one
//! register of effect records (read and compare-and-set, each of which may
//! fail while faults last), runs the functions, and wakes the attempts
//! that wait. For blobs it keeps the storage of every worker, which
//! survives its crashes ([`blobs`]). Every step of every core is recorded,
//! so two runs of one seed compare line by line.

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_membership::Message;
use noxerve_placement::WorkerId;
use noxerve_replication::effect::{self, Claim, Knowledge, Root};

use super::calls::{self, How};
use super::effects::{self, Attempt, EffectsInput};

use super::pins::{self, Object, Pins, Place};
use super::view;
use super::{Input, Output, links};
use crate::pedigree::Known;
use crate::wire::{Failure, FailureKind, Stored};
use crate::worker::Health;

mod blobs;
mod calling;
mod growth;
mod lives;
mod questions;
mod restart;
mod worker;

use growth::{HOLD, Plant};
use lives::Lives;
use worker::{Worker, view_machine};
#[cfg(test)]
mod tests;

/// The effect keys the workers' calls use.
const KEYS: u8 = 6;

/// The ticks a call may take, on the caller's pacer.
const CALL_TICKS: u64 = 400;

/// What a call answered: an outcome, or a failure.
type Answer = Result<Vec<u8>, Failure>;

fn addr(id: WorkerId) -> String {
    format!("quic://10.0.0.{id}:43100")
}

/// SplitMix64, for the choices of a test only.
pub(super) struct Rng(pub(super) u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(super) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }
}

#[derive(Debug)]
enum Event {
    Tick(WorkerId),
    /// A frame of membership, on life `life` of the link ([`lives`]),
    /// as each frame between workers below.
    Deliver {
        from: WorkerId,
        to: WorkerId,
        life: u64,
        message: Message,
    },
    Crash(WorkerId),
    Restart(WorkerId),
    /// Worker `from` asks `to` which voter set it uses, as listing `id`.
    PinQuery {
        from: WorkerId,
        to: WorkerId,
        id: u64,
        after: Option<Place>,
        all: bool,
        /// Not a question: `to` answers the one it kept again, as a push.
        pushed: bool,
        life: u64,
    },
    /// Worker `from` answers listing `id` of `to` with the set it uses,
    /// unless it named that before or leaves it out, and the digests of
    /// whom it knows.
    PinAnswer {
        from: WorkerId,
        to: WorkerId,
        id: u64,
        after: Option<Place>,
        set: Option<pins::PinnedSet>,
        knows: pins::Digests,
        complete: bool,
        life: u64,
    },
    /// A link between `at` and `of` opened, or, as a frame on it was
    /// lost, closed: links carry each frame, or close.
    Link {
        at: WorkerId,
        of: WorkerId,
        opened: bool,
    },
    /// Worker `from` asks `to` about whom it knows, for listing `id`.
    WorkersQuery {
        from: WorkerId,
        to: WorkerId,
        id: u64,
        universe: Option<pins::Asked>,
        view: Option<pins::Asked>,
        life: u64,
    },
    /// Worker `from` names whom it knows, for listing `id` of `to`.
    Workers {
        from: WorkerId,
        to: WorkerId,
        id: u64,
        universe: Option<pins::Ranges>,
        view: Option<pins::Ranges>,
        life: u64,
    },
    /// Worker `id` starts: it joins through a worker that is up, or starts
    /// the group if it is worker 1.
    Start(WorkerId),
    /// Worker `id`, in the incarnation `start`, asks to be admitted again.
    Admit {
        id: WorkerId,
        start: u64,
    },
    /// A link of worker `at` to a later start of worker `of`, which
    /// admitted it, opened: if `at` is still in limbo in its start
    /// `start`, it learns that the start that admitted it is gone, and is
    /// admitted again (docs/protocol.md, section 9.7).
    LaterStart {
        at: WorkerId,
        of: WorkerId,
        start: u64,
    },
    /// Worker `id`, in the incarnation `start`, joins the membership
    /// through `by`.
    EnterGroup {
        id: WorkerId,
        by: Option<WorkerId>,
        start: u64,
    },
    /// Every link between `at` and `gone` closed.
    Gone {
        at: WorkerId,
        gone: WorkerId,
    },
    /// Worker `.0` tries to use the one object, again until it has.
    Use(WorkerId),
    /// Worker `from` asks `to`, a member of `set`, to grant it the object
    /// on `set`.
    Propose {
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        epoch: u64,
        life: u64,
    },
    /// The answer.
    Proposed {
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        epoch: u64,
        answer: growth::VoterAnswer,
        life: u64,
    },
    /// Worker `.0` calls a function with effect key `.1`.
    Call(WorkerId, u8),
    /// An attempt of call `call` of start `from` reaches `to`.
    Request {
        from: (WorkerId, u64),
        call: u64,
        attempt: usize,
        to: WorkerId,
        key: u8,
        /// The ticks left of the call.
        left: u64,
        life: u64,
    },
    /// The answer of attempt `attempt` of call `call` reaches its caller.
    Reply {
        from: WorkerId,
        to: (WorkerId, u64),
        call: u64,
        attempt: usize,
        answer: Answer,
        life: u64,
    },
    /// The deadline of attempt `attempt` of call `call` came.
    Deadline {
        at: (WorkerId, u64),
        call: u64,
        attempt: usize,
    },
    /// What came of what attempt `attempt` of start `at` asked for, the
    /// `asked`-th time it asked.
    Effect {
        at: (WorkerId, u64),
        attempt: u64,
        asked: u64,
        event: effects::Event,
    },
    /// What happens to blobs.
    Blob(blobs::Event),
}

/// An attempt that waits: its start, its number, and how many actions it
/// had asked for.
type Waiter = ((WorkerId, u64), u64, u64);

/// An effect attempt as the bus drives it.
struct Running {
    key: u8,
    claim: Claim,
    caller: (WorkerId, u64),
    call: u64,
    /// Which attempt of the call it is.
    try_no: usize,
    /// The tick of its worker's pacer at which the call's deadline passes.
    deadline: u64,
    /// How many actions it asked for: an answer counts only for the last.
    asked: u64,
    /// The outcome of its run, once it ran.
    outcome: Option<Vec<u8>>,
    /// The life of the link its request came by.
    life: u64,
}

/// A call as its caller's bus driver keeps it.
struct Calling {
    key: u8,
    /// The bus time it began at.
    began: u64,
    /// The tick of the caller's pacer at which its deadline passes.
    deadline: u64,
    /// The workers its attempts went to, and whether each is under way.
    attempts: Vec<(WorkerId, bool)>,
    last: Option<Answer>,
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
    /// The register of effect records: one slot per key.
    register: BTreeMap<u8, Stored>,
    /// The runs of each key's function: their claims, and the roots of
    /// the calls that claimed.
    ran: BTreeMap<u8, Vec<(Claim, Root)>>,
    /// The last record of each key the register held.
    records: BTreeMap<u8, effect::Record>,
    /// What broke the rules of effect records.
    broken: Vec<String>,
    /// What each key's calls answered, with the bus time each began.
    answers: BTreeMap<u8, Vec<(u64, Answer)>>,
    /// The attempts that wait for the run under a claim.
    waiting: BTreeMap<Claim, Vec<Waiter>>,
    /// The calls begun after the faults ended.
    calm_calls: usize,
    /// The call being routed, until its number comes.
    routing: Option<Calling>,
    /// The effect attempt being begun, until its number comes.
    beginning: Option<Running>,
    /// The workers make calls: not in the runs of a group that grows.
    calling: bool,
    /// The bug planted in a run of growth.
    plant: Plant,
    /// What placement ranks by in a run of growth.
    salt: u64,
    /// Workers crash, before `calm`.
    crashes: bool,
    /// A worker that crashed may stay down long, past `calm`, and one of a
    /// run may never come back.
    lasting: bool,
    /// The worker that never comes back, if one does not.
    gone: Option<WorkerId>,
    /// The blobs of every worker.
    blobs: blobs::Field,
    /// The links between workers.
    lives: Lives,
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
            register: BTreeMap::new(),
            ran: BTreeMap::new(),
            records: BTreeMap::new(),
            broken: Vec::new(),
            answers: BTreeMap::new(),
            waiting: BTreeMap::new(),
            calm_calls: 0,
            routing: None,
            beginning: None,
            calling: true,
            plant: Plant::None,
            salt: seed,
            crashes: true,
            lasting: false,
            gone: None,
            blobs: blobs::Field::new(seed, n),
            lives: Lives::default(),
        };
        for id in 1..=n {
            let pace = 1 + bus.rng.below(3);
            let files = bus.blobs.open(id);
            bus.workers.insert(id, Worker::new(id, 1, pace, files));
            let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
            bus.input(id, Input::View(view::Input::Join(seeds)));
            let first = bus.rng.below(pace) + 1;
            bus.at(first, Event::Tick(id));
        }
        bus
    }

    /// Whether the bus loses the message it sends now.
    fn lost(&mut self) -> bool {
        self.now < self.calm && self.rng.chance(50)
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
        let mut files = Vec::new();
        for o in out {
            match o {
                Output::Blobs(_, o) => files.push(o),
                Output::View(view::Output::Send {
                    to,
                    addr: a,
                    via,
                    message,
                }) => self.send(id, to, a, via, message),
                Output::Calls(o) => self.calls_output(id, o),
                Output::Effects(attempt, o) => self.effects_output(id, attempt, o),
                Output::Pins(o) => self.pins_output(id, o),
                _ => {}
            }
        }
        self.carry_blobs(id, files);
    }

    /// The start of worker `id` now.
    fn start(&self, id: WorkerId) -> (WorkerId, u64) {
        (id, self.workers[&id].incarnation)
    }

    /// Whether start `at` is the one up now.
    fn live(&self, (id, incarnation): (WorkerId, u64)) -> bool {
        self.workers
            .get(&id)
            .is_some_and(|w| w.up && w.incarnation == incarnation)
    }

    /// Whether a message is lost, and how many copies of it arrive.
    fn copies(&mut self) -> usize {
        let faulty = self.now < self.calm;
        if faulty && self.rng.chance(50) {
            return 0;
        }
        if faulty && self.rng.chance(20) { 2 } else { 1 }
    }

    /// Whether a read or a compare-and-set of the register fails.
    fn register_fails(&mut self) -> bool {
        self.now < self.calm && self.rng.chance(30)
    }

    /// What worker `id` knows of starts: the latest start of every worker,
    /// and its own runs.
    fn known(&self, id: WorkerId) -> Known {
        let w = &self.workers[&id];
        Known::sim(
            (id, w.incarnation),
            self.workers
                .iter()
                .map(|(&id, w)| (id, w.incarnation))
                .collect(),
            w.running.clone(),
            w.runs,
        )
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
            let (life, message) = (self.life(from, to), message.clone());
            let frame = Event::Deliver {
                from,
                to,
                life,
                message,
            };
            self.post(from, to, delay, frame);
        }
    }

    fn handle(&mut self, event: Event) {
        self.log.push(format!("{} {event:?}", self.now));
        let Some(event) = self.arrived(event) else {
            return;
        };
        match event {
            Event::Tick(id) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                let (up, pace) = (w.up, w.pace);
                if up {
                    w.ticks += 1;
                    let now = w.ticks;
                    self.input(id, Input::Tick(now));
                    self.use_blobs(id);
                    // Calls, until a while after the faults end; the keys
                    // change with time, so that some are new.
                    if self.calling && self.now < self.calm + 2_000 && self.rng.chance(3) {
                        let key =
                            (self.now / 2_000) as u8 * KEYS + self.rng.below(KEYS.into()) as u8;
                        self.at(0, Event::Call(id, key));
                    }
                }
                self.at(pace, Event::Tick(id));
                // In a group that grows, the founder crashes too.
                let may_crash = up && (id != 1 || !self.calling);
                if self.crashes && self.now < self.calm && may_crash && self.rng.chance(1) {
                    self.at(0, Event::Crash(id));
                }
            }
            Event::Deliver {
                from, to, message, ..
            } => {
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
            Event::PinQuery {
                from,
                to,
                id,
                after,
                all,
                pushed,
                life,
            } => {
                if !self.workers[&to].up {
                    return self.unsent(from, to);
                }
                // The asker is in the universe before the answer is read.
                self.asked(to, from);
                let w = &self.workers[&to];
                // One that is not pinned names the set it learned of.
                let learned = w.used.clone().or_else(|| w.named.clone());
                let set = pins::PinnedSet {
                    pinned: w.chosen.is_some(),
                    from: (w.vote.from.clone())
                        .filter(|_| w.chosen.is_some())
                        .unwrap_or_default(),
                    ..pins::PinnedSet::first(w.chosen.clone().or(learned).unwrap_or_default())
                };
                let (p, none) = (w.pins(), pins::loss_tree_of([]).digest());
                let in_view = |v| v != from && p.sees(v);
                let out = !all && pins::leaves_out(to, &set.set, &[], in_view);
                let set = Some(set).filter(|s| !s.set.is_empty() && after.is_none() && !out);
                let (knows, complete) = match self.plant {
                    Plant::NameNobody => (Pins::new(to, 1).digests(from, none), true),
                    _ => (p.digests(from, none), p.answers_in_full(from)),
                };
                if self.lost() {
                    self.break_link(from, to);
                    return;
                }
                // One not complete is completed by a push.
                let w = self.workers.get_mut(&to).expect("a worker");
                match complete {
                    false => {
                        let at = (Object::Hold(HOLD.into()), Vec::new());
                        let next = set.as_ref().map(|_| at).or(after.clone());
                        w.kept.insert((from, life), (id, next, all));
                        let (asker, start, lost) = (from, id, false);
                        let input = pins::Input::Incomplete { asker, start, lost };
                        self.input(to, Input::Pins(input));
                    }
                    true => {
                        w.kept.remove(&(from, life));
                    }
                }
                // Its asker may fetch that view after this worker's changed.
                let (asker, view, fresh) = (from, knows.view, !pushed && after.is_none());
                let whole = complete;
                let answered = pins::Input::Answered {
                    asker,
                    view,
                    fresh,
                    whole,
                };
                self.input(to, Input::Pins(answered));
                // The answer goes back over the link the question came by.
                let delay = 1 + self.rng.below(30);
                let answer = Event::PinAnswer {
                    from: to,
                    to: from,
                    id,
                    after,
                    set,
                    knows,
                    complete,
                    life,
                };
                self.post(to, from, delay, answer);
            }
            Event::WorkersQuery {
                from,
                to,
                id,
                universe,
                view,
                life,
            } => {
                if !self.workers[&to].up {
                    return self.unsent(from, to);
                }
                if self.lost() {
                    return self.break_link(from, to);
                }
                let alone = Pins::new(to, 1);
                let p = match self.plant {
                    Plant::NameNobody => &alone,
                    _ => self.workers[&to].pins(),
                };
                let names = Event::Workers {
                    from: to,
                    to: from,
                    id,
                    universe: universe.map(|a| p.ranges(pins::List::Universe, from, &a)),
                    view: view.map(|a| p.ranges(pins::List::View, from, &a)),
                    life,
                };
                let delay = 1 + self.rng.below(30);
                self.post(to, from, delay, names);
            }
            Event::Workers {
                from,
                to,
                id,
                universe,
                view,
                ..
            } => {
                if self.workers[&to].up {
                    let names = pins::Input::Workers {
                        id,
                        from,
                        universe,
                        view,
                        losses: None,
                    };
                    self.input(to, Input::Pins(names));
                }
            }
            Event::PinAnswer {
                from,
                to,
                id,
                after,
                set,
                knows,
                complete,
                ..
            } => {
                if self.workers[&to].up {
                    let at = (Object::Hold(HOLD.into()), Vec::new());
                    self.input(
                        to,
                        Input::Pins(pins::Input::Listed {
                            id,
                            from,
                            start: 1,
                            after,
                            pins: set.map(|s| (at, s)).into_iter().collect(),
                            more: false,
                            knows,
                            complete,
                            lost: false,
                        }),
                    );
                }
            }
            Event::Link { at, of, opened } => {
                if self.workers[&at].up {
                    let input = match opened {
                        true => pins::Input::Linked(of),
                        false => pins::Input::Closed(of),
                    };
                    self.input(at, Input::Pins(input));
                }
            }
            Event::Gone { at, gone } => {
                // A link closes at both ends; the end that crashed is gone.
                self.workers
                    .get_mut(&at)
                    .expect("a worker")
                    .kept
                    .retain(|(asker, _), _| *asker != gone);
                if self.workers[&at].up {
                    self.input(at, Input::Pins(pins::Input::Gone(gone)));
                }
            }
            Event::Use(id) => self.try_use(id),
            Event::Propose {
                from,
                to,
                set,
                epoch,
                life,
            } => self.propose((from, to, life), set, epoch),
            Event::Proposed {
                from,
                to,
                set,
                epoch,
                answer,
                ..
            } => self.proposed(from, to, set, epoch, answer),
            Event::Start(id) => self.start_worker(id),
            Event::Admit { id, start } => {
                let w = &self.workers[&id];
                if w.up && w.incarnation == start {
                    match w.rejoins {
                        true => self.ask_again(id),
                        false => self.join(id),
                    }
                }
            }
            Event::LaterStart { at, of, start } => {
                let w = &self.workers[&at];
                if w.up && w.incarnation == start && w.admitted_by == Some(of) && self.in_limbo(at)
                {
                    self.join_again(at);
                }
            }
            Event::EnterGroup { id, by, start } => {
                let w = &self.workers[&id];
                if w.up && w.incarnation == start {
                    let seeds = by.map(addr).into_iter().collect();
                    self.input(id, Input::View(view::Input::Join(seeds)));
                }
            }
            Event::Crash(id) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                if w.up {
                    w.up = false;
                    let others: Vec<WorkerId> = self
                        .workers
                        .keys()
                        .copied()
                        .filter(|&w| !self.calling && w != id)
                        .collect();
                    for at in others {
                        let delay = 1 + self.rng.below(30);
                        self.at(delay, Event::Gone { at, gone: id });
                    }
                    // Up again when the faults end, at the latest; or, if
                    // crashes last, soon, much later, or never.
                    let soon = |rng: &mut Rng| 50 + rng.below(500);
                    let after = match self.lasting {
                        false => Some(soon(&mut self.rng).min(self.calm - self.now)),
                        true => match self.rng.below(8) {
                            0 if self.gone.is_none() => None,
                            1 | 2 => Some(1_000 + self.rng.below(30_000)),
                            _ => Some(soon(&mut self.rng)),
                        },
                    };
                    match after {
                        Some(after) => self.at(after, Event::Restart(id)),
                        None => self.gone = Some(id),
                    }
                    let workers: Vec<WorkerId> = self.workers.keys().copied().collect();
                    self.lives.ended(id, workers);
                    self.blobs_crashed(id);
                }
            }
            // A start after a crash is no step of an operator: it comes at
            // once, also of a worker that had not caught up.
            Event::Restart(id) => self.restart(id),
            Event::Call(id, key) => {
                if self.workers[&id].up {
                    if self.now >= self.calm {
                        self.calm_calls += 1;
                    }
                    self.call(id, key);
                }
            }
            Event::Request {
                from,
                call,
                attempt,
                to,
                key,
                left,
                life,
            } => {
                if self.workers[&to].up {
                    self.request(from, (call, attempt), (to, life), key, left);
                }
            }
            Event::Blob(event) => self.blob_event(event),
            Event::Reply {
                to,
                call,
                attempt,
                answer,
                ..
            } => self.attempted(to, call, attempt, answer),
            Event::Deadline { at, call, attempt } => self.attempted(
                at,
                call,
                attempt,
                Err(Failure::new(FailureKind::Timeout, "the deadline passed")),
            ),
            Event::Effect {
                at,
                attempt,
                asked,
                event,
            } => {
                let current = self
                    .workers
                    .get(&at.0)
                    .and_then(|w| w.attempts.get(&attempt))
                    .is_some_and(|r| r.asked == asked);
                if self.live(at) && current {
                    let now = self.workers[&at.0].ticks;
                    self.input(
                        at.0,
                        Input::Effects(EffectsInput::To(attempt, effects::Input { now, event })),
                    );
                }
            }
        }
    }

    /// What attempt `attempt` of call `call` of start `at` answered, if
    /// nothing has ended that attempt yet.
    fn attempted(&mut self, at: (WorkerId, u64), call: u64, attempt: usize, answer: Answer) {
        if !self.live(at) {
            return;
        }
        let w = self.workers.get_mut(&at.0).expect("a worker");
        let Some(c) = w.calls.get_mut(&call) else {
            return;
        };
        let (target, under_way) = &mut c.attempts[attempt - 1];
        if !std::mem::take(under_way) {
            return;
        }
        let target = *target;
        let failure = answer.as_ref().err().cloned();
        c.last = Some(answer);
        let now = w.ticks;
        self.input(
            at.0,
            Input::Calls(calls::Input::Attempted {
                id: call,
                target,
                failure,
                sent: true,
                now,
                own: Self::own(at.0),
            }),
        );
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
