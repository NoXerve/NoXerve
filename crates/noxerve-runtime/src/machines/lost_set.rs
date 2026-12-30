//! One register key through first uses, a join, a growth and a loss of
//! state at once, over the real `pins` state machine and the real search
//! for a set (`noxerve_replication::sets`): no write that completed is ever
//! missed.
//!
//! [`first_set`](super::first_set) shows that joins and first uses never
//! meet on two sets, with every worker keeping its state, and the model of
//! the register that a growth and a loss never lose a value, on a set that
//! is known. A **stray** first set, one that too few workers pinned and
//! that those who joined since dropped, needs both: a worker that lost its
//! state finds it, and may have voted for it.
//!
//! An operation is a write that says what it read. It has a query on a set
//! and then a store, and may go over to another set at any step; its
//! answers come one by one, and stay with it while its replicas lose their
//! state. A step of a join, of a recovery or of an install is one question
//! with its answer. A growth's freeze and seal are one step: the register's
//! own model takes them apart.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::sets::{self, Basis, Next, Placed, Search};

use noxerve_replication::tree::{Part, Tree};

use super::pins::{
    Input, Learned, List, Loss, Object, Output, PinnedSet, Pins, Place, loss_tree_of, ranges_of,
};

mod search;
mod tests;

/// How many replicas the key declares.
const REPLICAS: usize = 3;

/// The id of every worker's listings.
const LISTING: u64 = 1;

/// A set of operations, one bit each.
type Writes = u8;

/// What a run may do, and the bugs planted in it.
#[derive(Clone, Copy)]
struct Rules {
    /// The workers of the group at the start: 1 to this one.
    group: WorkerId,
    /// How many workers there are in the end.
    workers: WorkerId,
    /// How many operations run.
    ops: usize,
    /// How often workers lose their state.
    losses: u8,
    /// How often workers go down, and come back with their state.
    downs: u8,
    /// None joins while a worker is down, catches up or recovers, has a
    /// worker it has not heard since it lost its state, as the runbook has
    /// it, and none goes down or loses its state while one joins.
    one_at_a_time: bool,
    /// A worker may lose its state while another is down: that one is not
    /// there to say what it pinned.
    lose_while_down: bool,
    /// The placement takes any set for the one it gives: a worker that lost
    /// its state completes the only set that it may have voted for.
    completes: bool,
    /// A worker that catches up counts what another told it before that one
    /// lost its state.
    keeps_answers: bool,
    /// A replica without a set takes any that an operation names.
    takes_any: bool,
    /// A replica goes over to another first set though it stored a value or
    /// a seal on its own.
    leaves_values: bool,
}

/// What a replica holds of the key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Copy {
    set: Vec<WorkerId>,
    from: Vec<WorkerId>,
    awaiting: bool,
    /// The set it sealed a growth to, and what the seal carries.
    sealed: Option<(Vec<WorkerId>, Writes)>,
    /// The writes that its value includes.
    value: Writes,
}

impl Placed for Copy {
    type Ballot = ();

    fn set(&self) -> &[WorkerId] {
        &self.set
    }

    fn from(&self) -> &[WorkerId] {
        &self.from
    }

    fn is_awaiting(&self) -> bool {
        self.awaiting
    }

    fn sealed(&self) -> Option<((), &[WorkerId])> {
        self.sealed.as_ref().map(|(to, _)| ((), to.as_slice()))
    }

    fn proves_quorum(&self) -> bool {
        self.value != 0 || self.sealed.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Node {
    /// Shared with the worlds before until a step changes it: most steps
    /// leave most workers' pins as they were.
    pins: Arc<Pins>,
    copy: Copy,
    /// After a loss: the search for its set, and the sets it was told of.
    search: Option<(Search<Copy>, BTreeSet<Vec<WorkerId>>)>,
    /// The incarnation.
    start: u8,
    /// The losses it recorded.
    losses: BTreeMap<WorkerId, u8>,
    down: bool,
}

impl Node {
    fn pins_mut(&mut self) -> &mut Pins {
        Arc::make_mut(&mut self.pins)
    }

    /// Whether it answers for the key.
    fn serves(&self) -> bool {
        !self.down && !self.pins.is_catching_up() && self.search.is_none()
    }

    /// Whether its copy belongs to `set`.
    fn is_on(&self, id: WorkerId, set: &[WorkerId]) -> bool {
        self.copy.set == set && set.contains(&id) && !self.copy.awaiting
    }
}

/// An operation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Op {
    set: Vec<WorkerId>,
    /// The writes that completed before it began.
    after: Writes,
    /// What the answers to its query showed, or what it stores.
    seen: Writes,
    /// Who answered this phase, and in which incarnation.
    from: BTreeMap<WorkerId, u8>,
    stores: bool,
    done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    nodes: BTreeMap<WorkerId, Node>,
    ops: Vec<Op>,
    completed: Writes,
    /// The growth decided, and the value it carries.
    grown: Option<(Vec<WorkerId>, Vec<WorkerId>, Writes)>,
    lost: u8,
    downs: u8,
    /// An operation missed a write that completed before it began.
    missed: bool,
}

#[derive(Clone, Debug)]
enum Step {
    Join(WorkerId),
    /// A worker that catches up asks another for its pins.
    Ask(WorkerId, WorkerId),
    /// A worker loses its state and starts again, through another one: it
    /// sees whom that one sees, who may not have heard of a newcomer yet.
    Lose(WorkerId, WorkerId),
    Down(WorkerId),
    Back(WorkerId),
    /// A worker that looks for its set reads another's copy.
    Read(WorkerId, WorkerId),
    /// It starts over.
    Again(WorkerId),
    /// An operation begins on a set.
    Begin(Vec<WorkerId>),
    /// It goes over to another one.
    Turn(usize, Vec<WorkerId>),
    /// A replica answers it.
    Serve(usize, WorkerId),
    /// A worker that refused a set, and holds no value of another, finds
    /// that a quorum belongs to it.
    Confirm(WorkerId, Vec<WorkerId>),
    /// The members of a set that is too small seal a wider one.
    Grow(WorkerId),
    Install(WorkerId),
}

fn object() -> Object {
    Object::Register("r".into())
}

fn majority(n: usize) -> usize {
    n / 2 + 1
}

fn placed(rank: &[WorkerId], base: &BTreeSet<WorkerId>) -> Vec<WorkerId> {
    let first = rank.iter().copied().filter(|w| base.contains(w));
    let first: BTreeSet<_> = first.take(REPLICAS).collect();
    first.into_iter().collect()
}

impl World {
    /// Workers 1 to `rules.group`, caught up and in view of each other.
    fn new(rules: Rules) -> Self {
        let group: Vec<WorkerId> = (1..=rules.group).collect();
        let nodes = group.iter().map(|&id| {
            let mut pins = Pins::new(id, LISTING);
            pins.restore(group.iter().copied(), false);
            let mut out = Vec::new();
            pins.step(Input::View(group.clone()), &mut out);
            pins.step(Input::Complete, &mut out);
            let node = Node {
                pins: Arc::new(pins),
                copy: Copy::default(),
                search: None,
                start: 1,
                losses: BTreeMap::new(),
                down: false,
            };
            (id, node)
        });
        Self {
            nodes: nodes.collect(),
            ops: Vec::new(),
            completed: 0,
            grown: None,
            lost: 0,
            downs: 0,
            missed: false,
        }
    }

    /// Worker `id` records losses of state, with the start after each.
    fn record(&mut self, id: WorkerId, losses: &BTreeMap<WorkerId, u8>, rules: Rules) {
        for (&w, &start) in losses {
            let n = self.node(id);
            let known = n.losses.entry(w).or_default();
            if start > *known {
                *known = start;
                if rules.keeps_answers {
                    continue;
                }
                let lost = Input::Lost(w, start.into());
                n.pins_mut().step(lost, &mut Vec::new());
            }
        }
    }

    fn node(&mut self, id: WorkerId) -> &mut Node {
        self.nodes.get_mut(&id).expect("a worker that started")
    }

    fn up(&self) -> Vec<WorkerId> {
        let up = self.nodes.iter().filter(|(_, n)| !n.down);
        up.map(|(w, _)| *w).collect()
    }

    /// The members that answer for the first set `set`.
    fn on(&self, set: &[WorkerId]) -> Vec<WorkerId> {
        let on = |w: &WorkerId, n: &Node| n.serves() && n.is_on(*w, set);
        let nodes = self.nodes.iter();
        let on = nodes.filter(|(w, n)| on(w, n) && n.copy.from.is_empty());
        on.map(|(w, _)| *w).collect()
    }

    /// Whether a quorum of `set` answers for it, as for a first set.
    fn chosen(&self, set: &[WorkerId]) -> bool {
        !set.is_empty() && self.on(set).len() >= majority(set.len())
    }

    /// The sets that a worker or an operation may name for the key.
    fn sets(&self, rank: &[WorkerId]) -> BTreeSet<Vec<WorkerId>> {
        let placed = (self.nodes.values())
            .filter(|n| n.pins.is_settled())
            .map(|n| placed(rank, &n.pins.base(&[])));
        let held = self.nodes.values().map(|n| n.copy.set.clone());
        placed.chain(held).filter(|s| !s.is_empty()).collect()
    }

    fn input(&mut self, id: WorkerId, input: Input, rank: &[WorkerId], rules: Rules) {
        let mut out = Vec::new();
        self.node(id).pins_mut().step(input, &mut out);
        for o in out {
            match o {
                Output::AskWorkers {
                    id: of,
                    to,
                    universe,
                    view,
                    losses,
                } => {
                    let from = &self.nodes[&to];
                    let pins = &from.pins;
                    let losses = losses.map(|a| ranges_of(&loss_tree(from), &a));
                    // The losses the reply names are recorded first, as
                    // the driver does.
                    let named: BTreeMap<WorkerId, u8> = (losses.iter())
                        .flat_map(|r| &r.parts)
                        .flat_map(|(_, part)| match part {
                            Part::Keys(keys) => keys.clone(),
                            Part::Split { .. } => Vec::new(),
                        })
                        .map(|(w, start)| (w, u8::try_from(start).expect("a start of the model")))
                        .collect();
                    let answer = Input::Workers {
                        id: of,
                        from: to,
                        universe: universe.map(|a| pins.ranges(List::Universe, id, &a)),
                        view: view.map(|a| pins.ranges(List::View, id, &a)),
                        losses,
                    };
                    self.record(id, &named, rules);
                    self.input(id, answer, rank, rules);
                }
                Output::Learned(listed) => {
                    for learned in listed.into_values() {
                        self.take(id, learned, rank, rules);
                    }
                    self.input(id, Input::Stored, rank, rules);
                }
                Output::Told { from, pins } => {
                    for pin in pins.into_values() {
                        let n = self.node(id);
                        if let Some((_, told)) = &mut n.search {
                            let first = pin.from.is_empty().then(|| pin.set.clone());
                            told.extend(first.into_iter().chain(pin.rivals));
                            self.again(id, rank, rules);
                        } else if n.copy.set.is_empty() {
                            let lost = true;
                            let rivals = pin.rivals.clone();
                            self.take(id, Learned { pin, rivals, lost }, rank, rules);
                        }
                    }
                    self.input(id, Input::Took(from), rank, rules);
                }
                _ => {}
            }
        }
    }

    /// Stores what worker `id` learned of the key as it caught up.
    fn take(&mut self, id: WorkerId, learned: Learned, rank: &[WorkerId], rules: Rules) {
        let Learned { pin, rivals, lost } = learned;
        let n = self.node(id);
        n.copy = Copy {
            awaiting: pin.set.contains(&id) && !pin.from.is_empty() && !lost,
            set: pin.set.clone(),
            from: pin.from,
            ..Copy::default()
        };
        if lost {
            let first = n.copy.from.is_empty().then_some(pin.set);
            let told = rivals.into_iter().chain(first).collect();
            n.search = Some((Search::new(id, Vec::new(), Vec::new()), told));
            self.again(id, rank, rules);
        }
    }

    /// Worker `id` starts its search from what it was told.
    fn again(&mut self, id: WorkerId, rank: &[WorkerId], rules: Rules) {
        let n = self.node(id);
        let Some((_, told)) = n.search.take() else {
            return;
        };
        let mut search = Search::new(id, n.copy.set.clone(), n.copy.from.clone());
        let members: Vec<WorkerId> = told.iter().flatten().copied().collect();
        for set in &told {
            search.name(set, &[]);
        }
        search.places(&placed(rank, &n.pins.base(&members)));
        if rules.completes {
            search.places(&n.copy.set.clone());
        }
        n.search = Some((search, told));
    }

    fn steps(&self, rank: &[WorkerId], rules: Rules) -> Vec<Step> {
        let mut steps = Vec::new();
        let catching_up = self.nodes.values().any(|n| n.pins.is_catching_up());
        let restored = (self.nodes.values())
            .all(|n| !n.down && n.search.is_none() && n.pins.unheard().is_empty());
        let next = self.nodes.len() as WorkerId + 1;
        if next <= rules.workers && (!rules.one_at_a_time || (!catching_up && restored)) {
            steps.push(Step::Join(next));
        }
        let sets = self.sets(rank);
        for (&id, n) in &self.nodes {
            if n.down {
                steps.push(Step::Back(id));
                continue;
            }
            for &to in self.nodes.keys().filter(|w| **w != id) {
                let other = &self.nodes[&to];
                if other.down {
                    continue;
                }
                if n.pins.asks(to) || n.pins.unheard().contains(&to) {
                    steps.push(Step::Ask(id, to));
                }
                if let Some((search, _)) = &n.search
                    && !n.pins.is_catching_up()
                    && !other.pins.is_catching_up()
                    && let Next::Read { of, .. } = search.next(majority)
                    && of.contains(&to)
                {
                    steps.push(Step::Read(id, to));
                }
            }
            if n.search.is_some() && !n.pins.is_catching_up() {
                steps.push(Step::Again(id));
            }
            let may_go = !rules.one_at_a_time || !catching_up;
            let joins = |n: &Node| n.start == 1 && n.pins.is_catching_up();
            let silent = |n: &Node| n.down && rules.lose_while_down;
            let spared =
                (self.nodes.values()).all(|n| n.serves() || silent(n) || (may_go && joins(n)));
            if self.lost < rules.losses && n.serves() && spared {
                let by = self.nodes.iter().filter(|(w, n)| **w != id && n.serves());
                steps.extend(by.map(|(by, _)| Step::Lose(id, *by)));
            }
            if self.downs < rules.downs && may_go {
                steps.push(Step::Down(id));
            }
            let c = &n.copy;
            let holds = c.proves_quorum() && !rules.leaves_values;
            let stray = c.from.is_empty() && !c.awaiting && !holds;
            if n.serves() && (c.set.is_empty() || stray) && n.pins.is_settled() {
                let other = |s: &&Vec<WorkerId>| s.contains(&id) && **s != c.set;
                let of = sets.iter().filter(other).filter(|s| self.chosen(s));
                steps.extend(of.map(|s| Step::Confirm(id, s.clone())));
            }
            let grows = |n: &Node| {
                let to = placed(rank, &n.pins.base(&n.copy.set));
                self.chosen(&n.copy.set) && sets::precedes(&n.copy.set, &to)
            };
            if n.serves() && self.grown.is_none() && n.pins.is_settled() && grows(n) {
                steps.push(Step::Grow(id));
            }
            if let Some((to, ..)) = &self.grown
                && n.serves()
                && to.contains(&id)
                && !n.is_on(id, to)
            {
                steps.push(Step::Install(id));
            }
        }
        if self.ops.len() < rules.ops {
            steps.extend(sets.iter().cloned().map(Step::Begin));
        }
        for (i, op) in self.ops.iter().enumerate().filter(|(_, op)| !op.done) {
            for &w in &op.set {
                let n = self.nodes.get(&w).filter(|n| n.serves());
                if n.is_some_and(|n| op.from.get(&w) != Some(&n.start)) {
                    steps.push(Step::Serve(i, w));
                }
            }
            let others = sets.iter().filter(|s| **s != op.set);
            steps.extend(others.map(|s| Step::Turn(i, s.clone())));
        }
        steps
    }

    /// Worker `to` answers the question of `from`.
    fn ask(&mut self, from: WorkerId, to: WorkerId, rank: &[WorkerId], rules: Rules) {
        let id = LISTING;
        let Some((after, _)) = self.nodes[&from].pins.open_question(id, to) else {
            return;
        };
        self.input(to, Input::Asked(from), rank, rules);
        let mut view = self.nodes[&to].pins.view();
        if !view.contains(&from) {
            view.push(from);
            view.sort_unstable();
            self.input(to, Input::View(view), rank, rules);
        }
        let start = self.nodes[&from].start;
        if start > 1 {
            self.record(to, &BTreeMap::from([(from, start)]), rules);
        }
        let n = &self.nodes[&to];
        let lost = n.start > 1 && n.pins.is_catching_up();
        let complete = !lost && n.pins.answers_in_full(from);
        let pin = (!n.copy.set.is_empty() && after.is_none()).then(|| {
            let told = n.search.as_ref().map(|(_, told)| told.clone());
            let unsure = told.is_some() && n.copy.from.is_empty();
            PinnedSet {
                set: n.copy.set.clone(),
                from: n.copy.from.clone(),
                pinned: !unsure,
                unsure,
                rivals: match unsure {
                    true => told.into_iter().flatten().collect(),
                    false => Vec::new(),
                },
                sealed: (n.copy.sealed.clone()).map_or_else(Vec::new, |(to, _)| to),
            }
        });
        let place: Place = (object(), Vec::new());
        let answer = Input::Listed {
            id,
            from: to,
            start: u64::from(n.start),
            after,
            pins: pin
                .into_iter()
                .filter(|_| !lost)
                .map(|p| (place.clone(), p))
                .collect(),
            more: false,
            knows: n.pins.digests(from, losses(n)),
            complete,
            lost,
        };
        // Its asker may fetch that view after this worker's changed, as the
        // runtime keeps it.
        if let Input::Listed {
            knows,
            after,
            complete,
            ..
        } = &answer
        {
            let (asker, view, fresh, whole) = (from, knows.view, after.is_none(), *complete);
            let answered = Input::Answered {
                asker,
                view,
                fresh,
                whole,
            };
            self.input(to, answered, rank, rules);
        }
        self.input(from, answer, rank, rules);
    }

    /// The search of worker `id` ends if it can.
    fn found(&mut self, id: WorkerId) {
        let Some((search, _)) = self.nodes[&id].search.clone() else {
            return;
        };
        let Next::Found(found) = search.next(majority) else {
            return;
        };
        let mut copy = Copy {
            set: found.set,
            from: found.from,
            awaiting: found.basis == Basis::Awaiting,
            ..Copy::default()
        };
        match found.basis {
            Basis::Installed => {
                for (_, c) in &found.copies {
                    copy.value |= c.value;
                    copy.sealed = copy.sealed.take().or_else(|| c.sealed.clone());
                }
            }
            Basis::Sealed => {
                let of = found.copies.iter().find_map(|(_, c)| c.sealed.as_ref());
                copy.value = of.map_or(0, |(_, value)| *value);
            }
            Basis::Awaiting | Basis::Outside => {}
        }
        let n = self.node(id);
        n.copy = copy;
        n.search = None;
    }

    /// Replica `w` answers operation `i`.
    fn serve(&mut self, i: usize, w: WorkerId, rank: &[WorkerId], rules: Rules) {
        let Op {
            set, seen, stores, ..
        } = self.ops[i].clone();
        let n = self.node(w);
        if n.copy.set.is_empty() {
            if !set.iter().all(|w| n.pins.has_seen(*w)) {
                n.pins_mut().step(Input::Seen(set.clone()), &mut Vec::new());
            }
            let agreed = rules.takes_any || placed(rank, &n.pins.base(&set)) == set;
            if !n.pins.is_settled() || n.pins.withholds(&set, &object()) || !agreed {
                return;
            }
            n.copy.set.clone_from(&set);
        }
        if !n.is_on(w, &set) || n.copy.sealed.is_some() {
            return;
        }
        if stores {
            n.copy.value |= seen;
        }
        let (value, start, known) = (n.copy.value, n.start, n.losses.clone());
        let op = &mut self.ops[i];
        op.from.insert(w, start);
        op.from
            .retain(|w, start| known.get(w).is_none_or(|lost| *start >= *lost));
        if !stores {
            op.seen |= value;
        }
        if op.from.len() < majority(set.len()) {
            return;
        }
        if stores {
            op.done = true;
            self.completed |= 1 << i;
        } else {
            self.missed |= op.after & !op.seen != 0;
            op.stores = true;
            op.seen |= 1 << i;
            op.from.clear();
        }
    }

    fn take_step(&self, step: &Step, rank: &[WorkerId], rules: Rules) -> World {
        let mut w = self.clone();
        match step.clone() {
            Step::Join(id) => {
                let mut pins = Pins::new(id, LISTING);
                pins.restore([], true);
                let node = Node {
                    pins: Arc::new(pins),
                    copy: Copy::default(),
                    search: None,
                    start: 1,
                    losses: BTreeMap::new(),
                    down: false,
                };
                w.nodes.insert(id, node);
                let view = w.up();
                w.enter(id, view, false, rank, rules);
            }
            Step::Ask(from, to) => w.ask(from, to, rank, rules),
            Step::Lose(id, by) => {
                w.lost += 1;
                let view = w.nodes[&by].pins.view();
                let n = w.node(id);
                let mut pins = Pins::new(id, LISTING);
                pins.restore([], true);
                n.pins = Arc::new(pins);
                n.copy = Copy::default();
                n.search = None;
                n.start += 1;
                n.losses.clear();
                w.enter(id, view, true, rank, rules);
            }
            Step::Down(id) => {
                w.downs += 1;
                w.node(id).down = true;
                for at in w.up() {
                    let mut view = w.nodes[&at].pins.view();
                    view.retain(|v| *v != id);
                    w.input(at, Input::Gone(id), rank, rules);
                    w.input(at, Input::View(view), rank, rules);
                }
            }
            Step::Back(id) => {
                w.node(id).down = false;
                let up = w.up();
                for &at in &up {
                    let mut view = w.nodes[&at].pins.view();
                    if !view.contains(&id) && !w.nodes[&at].pins.is_catching_up() {
                        view.push(id);
                        view.sort_unstable();
                        w.input(at, Input::View(view), rank, rules);
                    }
                }
                w.input(id, Input::View(up), rank, rules);
            }
            Step::Read(id, from) => {
                let start = w.nodes[&id].start;
                w.record(from, &BTreeMap::from([(id, start)]), rules);
                let n = &w.nodes[&from];
                let (known, resolved) = (n.losses.clone(), n.search.is_none());
                let copy = n.copy.clone();
                w.record(id, &known, rules);
                let n = w.node(id);
                if let Some((search, _)) = &mut n.search {
                    let set = match search.next(majority) {
                        Next::Read { set, .. } => set,
                        Next::Found(_) => return w,
                    };
                    search.take(from, &set, sets::Answer { resolved, copy });
                }
                w.found(id);
            }
            Step::Again(id) => w.again(id, rank, rules),
            Step::Begin(set) => {
                let after = w.completed;
                w.ops.push(Op {
                    set,
                    after,
                    seen: 0,
                    from: BTreeMap::new(),
                    stores: false,
                    done: false,
                });
            }
            Step::Turn(i, set) => {
                let op = &mut w.ops[i];
                op.seen = if op.stores { 1 << i } else { op.seen & 1 << i };
                op.set = set;
                op.from.clear();
                op.stores = false;
            }
            Step::Serve(i, id) => w.serve(i, id, rank, rules),
            Step::Confirm(id, set) => {
                let on = || w.on(&set).into_iter().map(|m| &w.nodes[&m].copy);
                let copy = Copy {
                    value: on().fold(0, |v, c| v | c.value),
                    sealed: on().find_map(|c| c.sealed.clone()),
                    set: set.clone(),
                    ..Copy::default()
                };
                w.node(id).copy = copy;
            }
            Step::Grow(id) => {
                let n = &w.nodes[&id];
                let from = n.copy.set.clone();
                let to = placed(rank, &n.pins.base(&from));
                let on = w.on(&from);
                let value = on.iter().fold(0, |v, m| v | w.nodes[m].copy.value);
                for m in on {
                    w.node(m).copy.sealed = Some((to.clone(), value));
                }
                w.grown = Some((to, from, value));
            }
            Step::Install(id) => {
                let (set, from, value) = w.grown.clone().expect("a growth that is decided");
                w.node(id).copy = Copy {
                    set,
                    from,
                    value,
                    ..Copy::default()
                };
            }
        }
        w
    }

    /// Worker `id`, which started without state, joins the workers of `view`
    /// and catches up.
    fn enter(
        &mut self,
        id: WorkerId,
        view: Vec<WorkerId>,
        lost: bool,
        rank: &[WorkerId],
        rules: Rules,
    ) {
        self.input(id, Input::View(view.clone()), rank, rules);
        self.input(id, Input::Complete, rank, rules);
        let input = Input::CatchUp {
            declares: true,
            members: view.into_iter().filter(|w| *w != id).collect(),
            lost,
        };
        self.input(id, input, rank, rules);
    }

    /// The world without what no later step reads.
    fn reduced(mut self) -> World {
        for n in self.nodes.values_mut() {
            if n.pins.keeps_catch_up() {
                n.pins_mut().forget_catch_up();
            }
        }
        for op in self.ops.iter_mut().filter(|op| op.done) {
            *op = Op {
                set: Vec::new(),
                after: 0,
                seen: 0,
                from: BTreeMap::new(),
                stores: true,
                done: true,
            };
        }
        self
    }

    /// Two first sets have a quorum each, or an operation missed a write.
    fn is_wrong(&self) -> bool {
        let mut on: BTreeMap<&[WorkerId], usize> = BTreeMap::new();
        for (id, n) in &self.nodes {
            if n.search.is_none() && n.copy.from.is_empty() && n.copy.set.contains(id) {
                *on.entry(&n.copy.set).or_default() += 1;
            }
        }
        let chosen = on.iter().filter(|(set, n)| **n >= majority(set.len()));
        self.missed || chosen.count() > 1
    }

    /// Every worker joined, every operation ended, and every worker knows
    /// its set.
    fn ended(&self, rules: Rules) -> bool {
        self.nodes.len() == rules.workers as usize
            && self.ops.len() == rules.ops
            && self.ops.iter().all(|op| op.done)
            && self.nodes.values().all(Node::serves)
    }
}

fn loss_tree(n: &Node) -> Tree<Loss> {
    loss_tree_of(n.losses.iter().map(|(&w, &start)| (w, start.into())))
}

fn losses(n: &Node) -> [u8; 16] {
    loss_tree(n).digest()
}
