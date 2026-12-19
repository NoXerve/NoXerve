//! A Stateright model of how the first set of a name is decided, over the
//! real [`Decider`], [`Decision`], [`Move`] and [`Recovery`] of
//! [`noxerve_replication::parts`].
//!
//! # What is modelled
//!
//! - **One part, one name**, and at first nothing decided, nothing pinned.
//!   The part starts with the deciders of [`PartsModel::start`], with the
//!   founder alone by default; the other workers never decided for it.
//! - **Users.** Each proposes a set of its own for the name, as a worker
//!   does that sees other workers than the next, and then swaps the name's
//!   value from "never written" to its own; or it reads.
//! - **The name's own set** is one linearizable cell for each set of
//!   workers: a register whose replicas all run on one set is linearizable,
//!   which [`register_model`](crate::register_model) shows, from where this
//!   model ends. If a name ever had two sets, two users would use two cells,
//!   and the history shows the lost write.
//! - **Movers.** Each changes the part's deciders once: adds a worker,
//!   swaps one for another, or takes out one that leaves in good order.
//! - **Views.** A user, mover or recovery starts from the deciders of any
//!   number installed so far, as if it had joined through a worker with a view
//!   that old; and a worker hears at any time of deciders that came after
//!   those it knows, also of ones already replaced. The search picks: what a
//!   worker has heard is never relied on.
//! - **Network.** The requests in flight are a set: any of them can be
//!   handled next or never, so every order is explored, and a worker that is
//!   down or cut off is one whose requests wait. A reply reaches its sender
//!   in the same step; a late reply is a request handled late. Against the
//!   budget [`PartsModel::faults`], a request or its reply is lost, or a
//!   copy of it stays in flight.
//! - **Losses of state.** A worker loses its state if enough others know
//!   theirs: fewer than a majority of the deciders, present or next, are
//!   without it at a time, and many may be one after another
//!   ([`PartsModel::losses`]). One that decides alone loses it only until a
//!   majority of those before it stored that it has the part; if they store
//!   it later, the part waits until the worker has its old state back. With
//!   [`PartsModel::any_loss`] everybody may, and only progress is given up.
//! - **Kills.** A user or mover is gone for good at any step
//!   ([`PartsModel::kills`]). What it sent stays in flight.
//! - **Bound.** Rounds can refuse each other: runs stop where a ballot,
//!   stored or in flight, passes [`PartsModel::max_round`].
//!
//! # Properties
//!
//! - always: the history of the name is linearizable;
//! - always: the name has one decided set, over all numbers of deciders;
//! - always: a number of the part has one set of deciders;
//! - always: a decider that lost its state answers nothing;
//! - always: from here, once the messages arrive and without another fault,
//!   everything under way ends, or the only next decider reports that the part
//!   is unavailable, and it ends once that one has its state back;
//! - always: from here, with every user and mover gone, a single new user
//!   gets the part installed and open and decides a name never used; also
//!   while any worker is cut off without which the rest still are a
//!   majority of every set in use. These two run the state on, so they are
//!   checked on one state in [`PartsModel::progress_every`];
//! - sometimes: what keeps the model from being vacuous (see
//!   [`properties`](stateright::Model::properties)).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::parts::seats::Plan;
use noxerve_replication::parts::{
    Answer, Ask, Ballot, Decider, Deciders, Decision, Durable, Held, Move, Name, Outcome, Outgoing,
    Place, Recovery, Reply, Request, Table,
};

use crate::linearizable::{self, CasResult, Op, RegisterOp};

mod laws;
mod plant;
mod search;
mod walks;

pub use walks::{LateRequests, SplitMix};

/// A bug planted in the model's adapters, to show that the model finds it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PartsMutant {
    /// No planted bug.
    #[default]
    None,
    /// A move drops a vote that fewer than a majority of the deciders hold,
    /// taking the set for one that is in use nowhere.
    DropMinority,
    /// A move carries decided sets only, and drops votes.
    DecidedOnly,
    /// A decider that recovers counts itself among those it reads.
    CountItself,
    /// A user takes a set for decided once one decider voted for it.
    UseUndecided,
    /// A decider answers before its state is stored, and the write is lost.
    AnswerBeforeStore,
    /// A frozen decider still votes on names.
    FrozenVotes,
    /// Replies arrive without the recoveries they name: an answer from
    /// before a loss of state still counts.
    NoVoid,
    /// A mover counts each seal twice, so it installs what is not decided.
    EarlyInstall,
    /// A decider that recovers does not see the seals of those it reads, and
    /// goes back to the old deciders though it may have voted among the new.
    UnreadSeal,
    /// A mover tells the old deciders to forget the part once the first of
    /// the next ones is installed.
    EarlyRetire,
    /// A decider takes an install again, and forgets what it decided since.
    InstallAgain,
    /// A read takes one decider's word that the name was never used.
    LoneNever,
    /// A single next decider opens at once, before a majority of the
    /// deciders stored that it has the part.
    OpensEarly,
    /// It takes the word of one of three deciders that it was never open.
    LoneUnaware,
    /// A decider does not keep that it handed the part over.
    ForgetsHandOver,
    /// A worker that recovers forgets the part once one of the next deciders
    /// is installed, though the others may need what it holds.
    ForgetsOnOneWord,
    /// A worker that missed an install does not say which deciders it is
    /// still one of.
    SilentBehind,
    /// A decider keeps the first set it voted for, whatever is proposed
    /// later, and tells nobody: no second decision, but no first either.
    StickyVote,
}

/// What a user does, once the name's first set is found.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Task {
    /// Swaps the name's value from "never written" to its own, and proposes
    /// this set if the name has none.
    Use(Vec<WorkerId>),
    /// Reads the name's value, and decides nothing.
    Read,
    /// Changes the part's deciders.
    Move(Change),
}

/// A change of a part's deciders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Change {
    /// A worker joins them.
    Add(WorkerId),
    /// The first is gone, or has too many seats: the second takes its seat.
    Swap(WorkerId, WorkerId),
    /// A worker leaves in good order, and nobody takes its seat.
    Leave(WorkerId),
    /// All others leave, in one move.
    Only(WorkerId),
}

impl Change {
    fn of(self, members: &[WorkerId]) -> Option<Plan> {
        let (out, add) = match self {
            Change::Only(one) => {
                let to = vec![one];
                return (to != members).then_some(Plan { to, must: true });
            }
            Change::Add(add) => (None, Some(add)),
            Change::Swap(out, add) => (Some(out), Some(add)),
            Change::Leave(out) => (Some(out), None),
        };
        let mut to: Vec<WorkerId> = (members.iter().copied())
            .filter(|&w| Some(w) != out)
            .chain(add)
            .collect();
        to.sort_unstable();
        to.dedup();
        let plan = Plan { to, must: true };
        (plan.to != members && !plan.to.is_empty()).then_some(plan)
    }
}

/// A request in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sender.
    pub from: WorkerId,
    /// The receiver.
    pub to: WorkerId,
    /// The request.
    pub request: Request,
}

fn key(e: &Envelope) -> u64 {
    let mut h = DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

/// A worker that may decide for the part.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Node {
    decider: Decider,
    recovery: Option<Recovery>,
    /// Numbers its recoveries.
    ops: u64,
    /// What it lost as the only next decider, until it recovers: it may get
    /// it back.
    kept: Option<Durable>,
}

/// How far a user or mover is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Run {
    Idle,
    /// Finds or decides the set, and completes a move that stands in the
    /// way.
    Deciding {
        op: Decision,
        help: Option<Move>,
        call: usize,
        ops: u64,
    },
    /// Moves the part, and completes the move before it if that stands in
    /// the way.
    Moving {
        op: Move,
        help: Option<Move>,
        ops: u64,
    },
    Over,
    Killed,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    nodes: Vec<Node>,
    /// One for each task, and one more for the user that checks progress.
    runs: Vec<Run>,
    /// Requests in flight, sorted by a hash fixed across runs, no
    /// duplicates.
    net: Vec<(u64, Envelope)>,
    /// The name's value on each set it was used on.
    cells: BTreeMap<Vec<WorkerId>, u64>,
    history: Vec<Op>,
    clock: u64,
    faults: u8,
    losses: u8,
    kills: u8,
    /// The first set decided, as first learned.
    first: Option<Vec<WorkerId>>,
    /// The deciders of each number, as first installed.
    sets: BTreeMap<u64, Vec<WorkerId>>,
    /// The newest deciders of which a majority was installed.
    present: Deciders,
    /// Who stored a hand-over to a single decider, by its number, at any
    /// time: the decider may open once these are a majority.
    handed: Vec<(u64, WorkerId)>,
    unlinearizable: bool,
    two_firsts: bool,
    two_sets: bool,
    answered_lost: bool,
    marks: Marks,
}

/// What happened on the way to a state, for the report alone. Two states
/// that differ in nothing else are one.
#[derive(Clone, Copy, Debug, Default)]
struct Marks {
    carried: bool,
    recovered: bool,
    caught_up: bool,
    helped: bool,
    never: bool,
}

impl PartialEq for Marks {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Marks {}

impl Hash for Marks {
    fn hash<H: Hasher>(&self, _: &mut H) {}
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// A task starts, from the deciders of this number.
    Start(usize, u64),
    /// A request is handled, and its reply delivered.
    Deliver(Envelope),
    /// The same, and a copy of the request stays in flight.
    Duplicate(Envelope),
    /// A request is lost.
    Lose(Envelope),
    /// A request is handled, and its reply lost.
    LoseReply(Envelope),
    /// One whose requests are all gone takes a round of its loop.
    Tick(WorkerId),
    /// A worker loses its state, and recovers from the deciders of this
    /// number.
    Forget(WorkerId, u64),
    /// A worker hears of the deciders of this number, later than those it
    /// knows.
    Hear(WorkerId, u64),
    /// A user or mover is gone for good.
    Kill(usize),
}

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct PartsModel {
    /// How many workers there are: 1, 2, and so on.
    pub workers: u64,
    /// The part's first deciders.
    pub start: Vec<WorkerId>,
    /// What users and movers do.
    pub tasks: Vec<Task>,
    /// Requests and replies lost and repeated, at most.
    pub faults: u8,
    /// Losses of state, at most.
    pub losses: u8,
    /// Users and movers killed, at most.
    pub kills: u8,
    /// The largest round of a ballot explored.
    pub max_round: u64,
    /// Any worker may lose its state at any time, also the only one that
    /// knows something. Then the part may wait for good, so progress must
    /// not be checked, but every other law holds.
    pub any_loss: bool,
    /// Of workers that play the same part so far, only one takes the next
    /// step: what the others would do is the same with the names swapped.
    pub twins: bool,
    /// Users, movers and recoveries start from the deciders of any number so
    /// far, and workers hear of any later ones. Otherwise only from the first
    /// and the newest, and they hear of the newest.
    pub old_views: bool,
    /// Progress is checked on one state in so many; 0 for none.
    pub progress_every: u64,
    /// The planted bug.
    pub mutant: PartsMutant,
}

/// Users and movers are numbered from here.
const RUNNERS: WorkerId = 100;

fn name() -> Name {
    b"k".to_vec()
}

/// The name that the user decides who checks progress: one never used.
fn fresh() -> Name {
    b"p".to_vec()
}

impl PartsModel {
    /// A part decided by `start` among `workers` workers, and `tasks`, with
    /// no fault.
    pub fn new(workers: u64, start: &[WorkerId], tasks: Vec<Task>) -> Self {
        Self {
            workers,
            start: start.to_vec(),
            tasks,
            faults: 0,
            losses: 0,
            kills: 0,
            max_round: 2,
            any_loss: false,
            twins: false,
            old_views: true,
            progress_every: 0,
            mutant: PartsMutant::None,
        }
    }

    fn node(&self, id: WorkerId) -> Option<usize> {
        (1..=self.workers).position(|w| w == id)
    }

    fn runner(&self, id: WorkerId) -> Option<usize> {
        let i = usize::try_from(id.checked_sub(RUNNERS)?).ok()?;
        (i <= self.tasks.len()).then_some(i)
    }

    fn first_world(&self) -> World {
        let deciders = Deciders::new(0, self.start.iter().copied());
        let nodes = (1..=self.workers).map(|w| {
            let place = match deciders.holds(w) {
                true => Place::Held(Held {
                    deciders: deciders.clone(),
                    ..Held::default()
                }),
                false => Place::None,
            };
            let durable = Durable {
                place,
                ..Durable::default()
            };
            Node {
                decider: Decider::from_durable(w, 1, durable),
                recovery: None,
                ops: 0,
                kept: None,
            }
        });
        World {
            nodes: nodes.collect(),
            runs: vec![Run::Idle; self.tasks.len() + 1],
            net: Vec::new(),
            cells: BTreeMap::new(),
            history: Vec::new(),
            clock: 0,
            faults: self.faults,
            losses: self.losses,
            kills: self.kills,
            first: None,
            sets: BTreeMap::from([(0, deciders.members.clone())]),
            present: deciders,
            handed: Vec::new(),
            unlinearizable: false,
            two_firsts: false,
            two_sets: false,
            answered_lost: false,
            marks: Marks::default(),
        }
    }

    /// The deciders that were installed under `number`.
    fn numbered(w: &World, number: u64) -> Deciders {
        Deciders::new(number, w.sets[&number].iter().copied())
    }

    /// The newest deciders that any worker is installed as one of.
    fn newest(&self, w: &World) -> Deciders {
        let first = Deciders::new(0, self.start.iter().copied());
        let up = w.nodes.iter().filter(|n| !n.decider.is_recovering());
        up.filter_map(|n| n.decider.place().deciders())
            .max_by_key(|d| d.number)
            .cloned()
            .unwrap_or(first)
    }

    fn start(&self, w: &mut World, i: usize, from: Deciders) {
        let me = (RUNNERS + i as WorkerId, 1);
        if i == self.tasks.len() {
            let (op, out) = Decision::propose(me, 1, from, fresh(), [1]);
            w.runs[i] = Run::Deciding {
                op,
                help: None,
                call: 0,
                ops: 1,
            };
            w.send(me.0, out);
            return self.advance(w, i);
        }
        let (run, out) = match self.tasks[i].clone() {
            Task::Move(change) => match change.of(&from.members) {
                Some(plan) => {
                    let (op, out) = Move::start(me, 1, from, plan);
                    let run = Run::Moving {
                        op,
                        help: None,
                        ops: 1,
                    };
                    (run, out)
                }
                None => (Run::Over, Vec::new()),
            },
            task => {
                let value = me.0;
                w.clock += 1;
                let (op, (decision, out)) = match task {
                    Task::Use(set) => (
                        RegisterOp::Cas {
                            expected: None,
                            new: value,
                            result: CasResult::Swapped,
                        },
                        Decision::propose(me, 1, from, name(), set),
                    ),
                    _ => (RegisterOp::Read(None), Decision::find(me, 1, from, name())),
                };
                w.history.push(Op {
                    op,
                    call: w.clock,
                    ret: None,
                });
                let run = Run::Deciding {
                    op: decision,
                    help: None,
                    call: w.history.len() - 1,
                    ops: 1,
                };
                (run, out)
            }
        };
        w.runs[i] = run;
        w.send(me.0, out);
        self.advance(w, i);
    }

    /// Takes up what runner `i`'s operations came to: an outcome, or a move
    /// to complete first.
    fn advance(&self, w: &mut World, i: usize) {
        let id = RUNNERS + i as WorkerId;
        let mut out = Vec::new();
        let mut ended = None;
        let mut over = false;
        let complete = |ops: &mut u64, from: &Deciders, out: &mut Outgoing| {
            *ops += 1;
            let (mover, more) = Move::complete((id, 1), *ops, from.clone());
            out.extend(more);
            Some(mover)
        };
        match &mut w.runs[i] {
            Run::Moving { op, help, ops } => {
                if let Some(done) = help.as_ref().and_then(|h| h.done()).cloned() {
                    w.marks.helped = true;
                    *help = None;
                    out.extend(op.goes_on(&done));
                }
                match op.unfinished().cloned() {
                    Some(from) if help.is_none() => *help = complete(ops, &from, &mut out),
                    Some(_) => {}
                    None => *help = None,
                }
                over = op.done().is_some() || op.is_refused();
            }
            Run::Deciding {
                op,
                help,
                call,
                ops,
            } => {
                if let Some(to) = help.as_ref().and_then(|h| h.done()).cloned() {
                    w.marks.helped = true;
                    *help = None;
                    out.extend(op.retarget(&to));
                }
                let from = match op.is_blocked() {
                    true => Some(op.deciders().clone()),
                    false => op.unfinished().cloned(),
                };
                match from {
                    Some(from) if help.is_none() => *help = complete(ops, &from, &mut out),
                    Some(_) => {}
                    None => *help = None,
                }
                ended = op.outcome().cloned().map(|o| (o, *call));
            }
            _ => {}
        }
        w.send(id, out);
        if over {
            w.runs[i] = Run::Over;
        }
        if let Some((outcome, call)) = ended {
            w.runs[i] = Run::Over;
            if i < self.tasks.len() {
                self.end(w, i, outcome, call);
            }
        }
        w.prune(self.mutant);
    }

    /// A user knows the name's set, or that it has none: it does what it
    /// came for.
    fn end(&self, w: &mut World, i: usize, outcome: Outcome, call: usize) {
        let first = match outcome {
            Outcome::First { first, .. } => Some(first),
            Outcome::Never | Outcome::Reported => None,
        };
        if let Some(first) = &first {
            w.learned(first);
        }
        let value = first.as_ref().and_then(|f| w.cells.get(f).copied());
        let op = match (&mut w.history[call].op, first) {
            (RegisterOp::Cas { new, result, .. }, Some(first)) => {
                *result = match value {
                    Some(found) => CasResult::Found(Some(found)),
                    None => CasResult::Swapped,
                };
                if value.is_none() {
                    w.cells.insert(first, *new);
                }
                return w.returned(call);
            }
            (op, _) => op,
        };
        *op = RegisterOp::Read(value);
        w.marks.never |= value.is_none() && !matches!(self.tasks[i], Task::Use(_));
        w.returned(call);
    }

    /// Hands a request to its worker, and the reply back unless it is lost.
    fn deliver(&self, w: &mut World, e: Envelope, reply_lost: bool) {
        let Some(n) = self.node(e.to) else { return };
        let was_lost = w.nodes[n].decider.is_recovering();
        let Some(mut reply) = plant::handle(self.mutant, &mut w.nodes[n].decider, &e) else {
            return;
        };
        w.answered_lost |= was_lost && reply.answer != Answer::Recovering;
        self.notice(w, n);
        if matches!(reply.answer, Answer::Behind { .. }) {
            self.catch_up(w, n, &e.request.deciders);
        }
        if reply_lost {
            return;
        }
        plant::reply(self.mutant, w, &e, &mut reply);
        if self.node(e.from).is_some() {
            self.recover(w, &e, reply);
        } else if let Some(i) = self.runner(e.from) {
            self.reply(w, i, &e, reply);
        }
    }

    /// A worker that missed an install reads the deciders it belongs to.
    fn catch_up(&self, w: &mut World, n: usize, deciders: &Deciders) {
        let node = &mut w.nodes[n];
        let me = n as WorkerId + 1;
        let place = node.decider.place().deciders();
        let behind = place.is_none_or(|d| d.number < deciders.number);
        if !behind || !deciders.holds(me) || node.decider.is_recovering() {
            return;
        }
        // It catches up one move at a time: the first that it missed may
        // have to be completed before the next one.
        let earlier = |r: &Recovery| r.deciders().number > deciders.number;
        let out = match &mut node.recovery {
            Some(r) if !earlier(r) => r.retarget(deciders),
            _ => {
                node.ops += 1;
                let me = (me, node.decider.incarnation());
                let (r, out) = Recovery::behind(me, node.ops, deciders.clone());
                node.recovery = Some(r);
                out
            }
        };
        w.send(me, out);
    }

    /// Hands a reply to the recovery of the worker that asked.
    fn recover(&self, w: &mut World, e: &Envelope, reply: Reply) {
        let Some(n) = self.node(e.from) else { return };
        let node = &mut w.nodes[n];
        let Some(recovery) = &mut node.recovery else {
            return;
        };
        let me = e.from;
        let mut out = Vec::new();
        for (from, reply) in plant::read(self.mutant, me, e, reply) {
            out.extend(recovery.handle(from, reply));
        }
        if let Some(found) = recovery.done().cloned() {
            let lost = node.decider.is_recovering();
            node.decider.recover(found);
            node.recovery = None;
            // Gone back as the only next decider that never opened, it may
            // lose its state again: an old copy still holds what it lost.
            if node.decider.held().is_some() {
                node.kept = None;
            }
            w.marks.recovered |= lost;
            w.marks.caught_up |= !lost;
            self.notice(w, n);
        }
        w.send(me, out);
        w.prune(self.mutant);
    }

    /// Hands a reply to the operation of runner `i` that asked.
    fn reply(&self, w: &mut World, i: usize, e: &Envelope, reply: Reply) {
        let undecided = self.mutant == PartsMutant::UseUndecided;
        let lone = self.mutant == PartsMutant::LoneNever;
        let twice = self.mutant == PartsMutant::EarlyInstall && reply.answer == Answer::Sealed;
        let retires = (self.mutant == PartsMutant::EarlyRetire
            && reply.answer == Answer::Installed)
            .then(|| w.nodes.clone());
        let mut out = Vec::new();
        let mut first = None;
        let mut never = false;
        match &mut w.runs[i] {
            Run::Moving { op, help, .. } => {
                let of_help = |h: &&mut Move| h.id().op == reply.id.op;
                let mover = help.as_mut().filter(of_help).unwrap_or(op);
                out.extend(plant::moves(mover, e, reply, twice));
            }
            Run::Deciding { op, help, .. } => {
                if let Some(mover) = help
                    && mover.id().op == reply.id.op
                {
                    out.extend(plant::moves(mover, e, reply, twice));
                } else {
                    let current = op.id() == reply.id;
                    if undecided
                        && current
                        && reply.answer == Answer::Accepted
                        && let Ask::Accept { set, .. } = &e.request.ask
                    {
                        first = Some(set.clone());
                    }
                    let finds = matches!(e.request.ask, Ask::Lookup { .. });
                    let open = matches!(reply.answer, Answer::Open { vote: None, .. });
                    never = lone && current && finds && open;
                    out.extend(op.handle(e.to, reply));
                }
            }
            _ => {}
        }
        w.send(e.from, out);
        if let (Some(nodes), Ask::Install { to, .. }) = (retires, &e.request.ask) {
            plant::retire(w, &nodes, e, to);
        }
        if let Run::Deciding { call, .. } = w.runs[i] {
            let early = match (first, never) {
                (Some(first), _) => Some(Outcome::First {
                    first,
                    newest: None,
                }),
                (None, true) => Some(Outcome::Never),
                (None, false) => None,
            };
            if let Some(outcome) = early.filter(|_| i < self.tasks.len()) {
                w.runs[i] = Run::Over;
                self.end(w, i, outcome, call);
            }
        }
        self.advance(w, i);
    }

    /// Takes in what worker `n` holds now: the laws on what is installed.
    fn notice(&self, w: &mut World, n: usize) {
        // A catch-up that the worker got ahead of ends: it was installed.
        let node = &mut w.nodes[n];
        let ahead = |r: &Recovery| {
            let place = node.decider.place().deciders();
            place.is_some_and(|d| d.number >= r.deciders().number)
        };
        if !node.decider.is_recovering() && node.recovery.as_ref().is_some_and(ahead) {
            node.recovery = None;
        }
        // Who stored a hand-over to a single decider, at any time: once a
        // majority of those before did, it may open.
        let id = n as WorkerId + 1;
        let held = w.nodes[n].decider.held();
        let stored = held.filter(|h| h.handed_over.is_some());
        let single = stored
            .and_then(|h| h.sealed.as_ref())
            .filter(|s| s.to.len() == 1);
        if let Some(h) = stored.filter(|_| single.is_some()) {
            let entry = (h.deciders.number + 1, id);
            if let Err(at) = w.handed.binary_search(&entry) {
                w.handed.insert(at, entry);
            }
        }
        let Some(held) = w.nodes[n].decider.held().cloned() else {
            return;
        };
        let Deciders { number, members } = held.deciders.clone();
        let known = w.sets.entry(number).or_insert_with(|| members.clone());
        w.two_sets |= *known != members;
        for (_, entry) in held.table.0.iter().filter(|(k, _)| **k == name()) {
            if let Some(first) = entry.first() {
                w.marks.carried |= number > 0 && w.first.is_none();
                w.learned(first);
            }
        }
        for n in 0..w.nodes.len() {
            let Some(d) = w.nodes[n].decider.held().map(|h| &h.deciders) else {
                continue;
            };
            if d.number > w.present.number && self.is_present(w, d) {
                w.present = d.clone();
            }
        }
    }

    fn forget(&self, w: &mut World, id: WorkerId, number: u64) {
        let Some(n) = self.node(id) else { return };
        let deciders = Self::numbered(w, number);
        let node = &mut w.nodes[n];
        let incarnation = node.decider.incarnation() + 1;
        let closed = node.decider.held().is_some_and(|h| h.closed.is_some());
        // Lost again before it recovered: what it lost first is still what
        // an old copy holds.
        let kept = node.kept.take();
        node.kept = if closed {
            Some(node.decider.durable().clone())
        } else {
            kept
        };
        node.decider = Decider::recovering(id, incarnation);
        node.ops += 1;
        let (recovery, out) = Recovery::lost((id, incarnation), node.ops, deciders);
        node.recovery = Some(recovery);
        w.net.retain(|(_, e)| e.from != id);
        w.send(id, out);
    }

    /// Whether worker `n` would do anything on hearing of `deciders`.
    fn would_hear(&self, w: &World, n: usize, deciders: &Deciders) -> bool {
        let node = &w.nodes[n];
        if let Some(r) = &node.recovery {
            return r.takes(deciders);
        }
        let place = node.decider.place().deciders();
        deciders.holds(n as WorkerId + 1) && place.is_none_or(|d| d.number < deciders.number)
    }

    /// Worker `n` hears of `deciders`.
    fn hear(&self, w: &mut World, n: usize, deciders: &Deciders) {
        if !self.would_hear(w, n, deciders) {
            return;
        }
        match &mut w.nodes[n].recovery {
            Some(r) => {
                let out = r.retarget(deciders);
                w.send(n as WorkerId + 1, out);
            }
            None => self.catch_up(w, n, deciders),
        }
    }

    /// One round of the loop of `id`.
    fn tick(&self, w: &mut World, id: WorkerId) {
        if let Some(n) = self.node(id) {
            let out = w.nodes[n].recovery.as_mut().map(|r| r.resend());
            w.send(id, out.unwrap_or_default());
        } else if let Some(i) = self.runner(id) {
            let out = match &mut w.runs[i] {
                Run::Moving { help: Some(h), .. } | Run::Deciding { help: Some(h), .. } => h.tick(),
                Run::Moving { op, .. } => op.tick(),
                Run::Deciding { op, .. } => op.tick(),
                _ => Vec::new(),
            };
            w.send(id, out);
            self.advance(w, i);
        }
    }

    /// A description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let mut out = String::new();
        for (n, node) in w.nodes.iter().enumerate() {
            let what = match node.decider.place() {
                _ if node.decider.is_recovering() => "lost".to_string(),
                Place::None => "-".to_string(),
                Place::Moved(d) => format!("left for {}{:?}", d.number, d.members),
                Place::Held(h) => {
                    let entry = h.table.0.get(&name()).map(|e| {
                        let vote = e.vote.as_ref().map(|v| (v.ballot.round, &v.set));
                        format!("{vote:?}{}", if e.decided { "!" } else { "" })
                    });
                    let sealed = h.sealed.as_ref().map(|s| (s.ballot.round, &s.to));
                    format!(
                        "{}{:?} {} frozen {} sealed {sealed:?} closed {:?} handed over {:?}",
                        h.deciders.number,
                        h.deciders.members,
                        entry.unwrap_or_default(),
                        h.promised.round,
                        h.closed,
                        h.handed_over,
                    )
                }
            };
            let _ = write!(out, "{}: {what} | ", n + 1);
        }
        let ops: Vec<_> = w.history.iter().map(|o| (o.op, o.ret.is_some())).collect();
        let _ = write!(out, "{ops:?}");
        out
    }
}

impl World {
    fn send(&mut self, from: WorkerId, out: Outgoing) {
        for (to, request) in out {
            let e = Envelope { from, to, request };
            let k = key(&e);
            if !self.net.iter().any(|(x, y)| *x == k && *y == e) {
                let at = self.net.partition_point(|(x, _)| *x < k);
                self.net.insert(at, (k, e));
            }
        }
    }

    fn remove(&mut self, e: &Envelope) {
        self.net.retain(|(_, x)| x != e);
    }

    /// Drops the requests that nobody waits for and that can change nothing
    /// any more.
    fn prune(&mut self, mutant: PartsMutant) {
        // A worker that loses its state may promise again what it promised
        // before, and a planted bug may act on what the protocol ignores.
        let settled = self.losses == 0
            && mutant == PartsMutant::None
            && !self.nodes.iter().any(|n| n.decider.is_recovering());
        let net = std::mem::take(&mut self.net);
        let lives = |e: &Envelope| {
            let reads = matches!(
                e.request.ask,
                Ask::Lookup { .. } | Ask::Peek | Ask::Join { .. }
            );
            e.from < RUNNERS || self.is_awaited(e) || !(reads || settled && self.is_spent(e))
        };
        let net = net.into_iter().filter(|(_, e)| lives(e)).collect();
        self.net = net;
    }

    /// Whether its sender still takes the reply to `e`.
    fn is_awaited(&self, e: &Envelope) -> bool {
        let run = usize::try_from(e.from - RUNNERS).ok();
        match run.and_then(|i| self.runs.get(i)) {
            Some(Run::Moving { op, help, .. }) => {
                op.id() == e.request.id || help.as_ref().is_some_and(|h| h.id() == e.request.id)
            }
            Some(Run::Deciding { op, help, .. }) => {
                op.id() == e.request.id || help.as_ref().is_some_and(|h| h.id() == e.request.id)
            }
            _ => false,
        }
    }

    /// Whether `e` changes nothing at its worker, and never will while
    /// nobody loses a state: the worker is as far as the request or further,
    /// and what it promised and decided there only grows.
    fn is_spent(&self, e: &Envelope) -> bool {
        let number = match &e.request.ask {
            Ask::Install { to, .. } | Ask::Retire { to } => to.number,
            _ => e.request.deciders.number,
        };
        let Some(node) = usize::try_from(e.to - 1)
            .ok()
            .and_then(|n| self.nodes.get(n))
        else {
            return true;
        };
        let place = node.decider.place().deciders();
        place.is_some_and(|d| d.number >= number) && {
            let mut after = node.decider.clone();
            after.handle(e.from, e.request.clone());
            after == node.decider
        }
    }

    fn waits_on_nothing(&self, id: WorkerId) -> bool {
        !self.net.iter().any(|(_, e)| e.from == id)
    }

    /// Whether `id` runs something that its loop drives.
    fn is_busy(&self, id: WorkerId) -> bool {
        match id.checked_sub(RUNNERS).map(usize::try_from) {
            Some(Ok(i)) => matches!(self.runs[i], Run::Moving { .. } | Run::Deciding { .. }),
            _ => usize::try_from(id - 1).is_ok_and(|n| self.nodes[n].recovery.is_some()),
        }
    }

    /// How many of `d` are installed as such, or were.
    fn installed(&self, d: &Deciders) -> usize {
        let holds = |n: &Node| {
            let number = n.decider.held().map(|h| h.deciders.number);
            number.is_some_and(|number| number >= d.number)
        };
        let of = (self.nodes.iter().enumerate()).filter(|(n, _)| d.holds(*n as WorkerId + 1));
        of.filter(|(_, n)| holds(n)).count()
    }

    /// Somebody takes `first` for the name's decided set.
    fn learned(&mut self, first: &[WorkerId]) {
        match &self.first {
            Some(known) => self.two_firsts |= known != first,
            None => self.first = Some(first.to_vec()),
        }
    }

    fn returned(&mut self, call: usize) {
        self.clock += 1;
        self.history[call].ret = Some(self.clock);
        self.unlinearizable |= !linearizable::check(&self.history);
    }
}
