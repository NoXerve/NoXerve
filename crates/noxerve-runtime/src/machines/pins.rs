//! The `pins` state machine: the one rule by which every replicated object
//! that keeps a set of workers, a register key's replicas and a hold's
//! voters, pins that set, as workers join.
//!
//! **The universe.** Every worker this worker has seen: in a view, in a
//! set a request names, or asking it for a listing. It only grows. A first
//! set is placed over the universe ([`Pins::base`]), never over the view,
//! which also shrinks.
//!
//! **The rule.**
//!
//! 1. A first set is placed over the universe. Placement ranks workers the
//!    same way whatever else is in the universe, so a set placed later,
//!    over a larger universe, differs from the first one only by workers
//!    that came since.
//! 2. A worker that came since started without state, and learned every
//!    pin from every worker of its universe before it answers or chooses:
//!    it catches up. Each worker it asks adds it to its universe first, so
//!    a set chosen after that answer is placed with the newcomer in view.
//! 3. A member with no pin accepts only the set that placement over its
//!    own universe, and the set's members, gives.
//! 4. A set is chosen only once this worker is **settled**: it caught up,
//!    if it had to, and its first view is complete (the `view` state
//!    machine's [`Output::Complete`](super::view::Output::Complete)).
//!    Both are events; no count of rounds stands in for either.
//!
//! How a set too small for its object then grows is the object's own: a
//! register key's set grows by an agreed step on the old set (see
//! `noxerve_replication::register`) to members of the current view
//! ([`Pins::outside`]); a hold's chosen set, until a voter takes it,
//! follows the universe ([`Output::Grown`]).
//!
//! **Catching up.** Given [`Input::CatchUp`], the machine asks every other
//! worker of the universe for its pins of each object, again every
//! [`RESEND_TICKS`] ticks of the pacer, until each has answered; an answer
//! from a worker that lost its state counts only once complete. Then it
//! gives [`Output::Learned`], and once the driver stored that,
//! [`Input::Stored`], the worker has caught up.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::pacer::Every;

/// The ticks of the pacer between two askings of a catch-up's listings:
/// those between two resends of a register operation.
pub(crate) const RESEND_TICKS: u64 = crate::replicas::RESEND_TICKS;

/// An object whose set is pinned: a register object or a hold, by name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Object {
    /// The register object of this name: a pin per key.
    Register(String),
    /// The hold of this name: one voter set.
    Hold(String),
}

/// A register key: its object's name and the key.
pub(crate) type Key = (String, Vec<u8>);

/// A set of workers, and the worker that named it.
pub(crate) type NamedSet = (WorkerId, Vec<WorkerId>);

/// One input to the `pins` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The members of a new view: seen, and the workers a set grows to.
    View(Vec<WorkerId>),
    /// Workers seen otherwise: the members of a set a request names, or a
    /// worker that asked for a listing.
    Seen(Vec<WorkerId>),
    /// The first view is complete.
    Complete,
    /// Catch up on the pins of `objects`. Given once, to a worker that
    /// started without state.
    CatchUp(Vec<Object>),
    /// A tick of the pacer.
    Tick,
    /// Worker `from` answered listing `id` about `object`: the pins it
    /// holds, by key (a hold's one set under the empty key), and whether
    /// its list is complete.
    Listed {
        /// The listing's id.
        id: u64,
        /// Who answered.
        from: WorkerId,
        /// What about.
        object: Object,
        /// The pins: per key, the set and whether a growth reached it. A
        /// hold's answer names one set, under an empty key.
        pins: Vec<(Vec<u8>, PinnedSet)>,
        /// Whether the list is complete: false from a worker that lost its
        /// state and has not caught up.
        complete: bool,
    },
    /// The driver stored what [`Output::Learned`] gave.
    Stored,
}

/// One output of the `pins` state machine, in the order it takes effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The universe grew to these workers: store it.
    Store(Vec<WorkerId>),
    /// Ask worker `to` for its pins of `object`, as listing `id`.
    Ask {
        /// The listing's id.
        id: u64,
        /// The worker asked.
        to: WorkerId,
        /// What about.
        object: Object,
    },
    /// Every worker answered: for each register key listed, the widest set
    /// named, its newest, and whether a growth reached it. Store each key's
    /// replica, and each hold's voter set ([`Pins::named`]), then give
    /// [`Input::Stored`].
    Learned(BTreeMap<Key, PinnedSet>),
    /// The worker is settled: a first set may be chosen now.
    Settled,
    /// The universe grew after the worker settled.
    Grown,
}

/// A set a worker named in a listing.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PinnedSet {
    /// The set, sorted.
    pub(crate) set: Vec<WorkerId>,
    /// Whether a growth reached it.
    pub(crate) grown: bool,
}

impl PinnedSet {
    /// A set no growth reached.
    pub(crate) fn first(set: Vec<WorkerId>) -> Self {
        Self { set, grown: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CatchUp {
    /// The listings not answered yet, by object and worker; `None` before
    /// [`Input::CatchUp`].
    pending: Option<BTreeSet<(Object, WorkerId)>>,
    /// Per register key, the widest set named.
    widest: BTreeMap<Key, PinnedSet>,
    /// [`Output::Learned`] was given.
    learned: bool,
}

/// The `pins` state machine. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pins {
    me: WorkerId,
    universe: BTreeSet<WorkerId>,
    /// The members of the current view.
    view: BTreeSet<WorkerId>,
    /// While this worker catches up.
    catch_up: Option<CatchUp>,
    /// The first view is complete.
    complete: bool,
    settled: bool,
    /// Per hold, the voter sets workers named as this worker caught up.
    named: BTreeMap<String, Vec<NamedSet>>,
    resend: Every,
    /// The id of this worker's listings.
    listing: u64,
}

impl Pins {
    /// The machine of worker `me`, which knows only itself, and asks its
    /// listings as `listing`.
    pub(crate) fn new(me: WorkerId, listing: u64) -> Self {
        Self {
            me,
            universe: BTreeSet::from([me]),
            view: BTreeSet::from([me]),
            catch_up: None,
            complete: false,
            settled: false,
            named: BTreeMap::new(),
            resend: Every::new(RESEND_TICKS),
            listing,
        }
    }

    /// Takes in the universe and the catch-up mark a run before stored:
    /// part of building the machine, before its first step.
    pub(crate) fn restore(
        &mut self,
        universe: impl IntoIterator<Item = WorkerId>,
        catching_up: bool,
    ) {
        self.universe.extend(universe);
        if catching_up {
            self.catch_up.get_or_insert_with(CatchUp::default);
        }
    }

    /// The workers a first set is placed among: the universe and `with`,
    /// the members of a set a request names.
    pub(crate) fn base(&self, with: &[WorkerId]) -> BTreeSet<WorkerId> {
        self.universe.iter().chain(with).copied().collect()
    }

    /// The members of the current view that `set` does not hold: the
    /// workers a set too small for its object grows to.
    pub(crate) fn outside(&self, set: &[WorkerId]) -> Vec<WorkerId> {
        self.view
            .iter()
            .copied()
            .filter(|w| !set.contains(w))
            .collect()
    }

    /// The universe, sorted.
    pub(crate) fn universe(&self) -> Vec<WorkerId> {
        self.universe.iter().copied().collect()
    }

    /// Whether this worker started without state and has not caught up.
    pub(crate) fn is_catching_up(&self) -> bool {
        self.catch_up.is_some()
    }

    /// Whether a first set may be chosen: see rule 4.
    pub(crate) fn is_settled(&self) -> bool {
        self.settled
    }

    /// The voter sets of hold `name` that workers named as this worker
    /// caught up.
    pub(crate) fn named(&self, name: &str) -> &[NamedSet] {
        self.named.get(name).map_or(&[], Vec::as_slice)
    }

    fn ask(&self, out: &mut Vec<Output>) {
        let Some(pending) = self.catch_up.as_ref().and_then(|c| c.pending.as_ref()) else {
            return;
        };
        for (object, to) in pending {
            out.push(Output::Ask {
                id: self.listing,
                to: *to,
                object: object.clone(),
            });
        }
    }

    fn learned(&mut self, out: &mut Vec<Output>) {
        let Some(c) = self.catch_up.as_mut() else {
            return;
        };
        if c.learned || c.pending.as_ref().is_none_or(|p| !p.is_empty()) {
            return;
        }
        c.learned = true;
        out.push(Output::Learned(c.widest.clone()));
    }

    fn settle(&mut self, out: &mut Vec<Output>) {
        if !self.settled && self.complete && self.catch_up.is_none() {
            self.settled = true;
            out.push(Output::Settled);
        }
    }
}

impl Machine for Pins {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::View(members) => {
                self.view = members.iter().copied().collect();
                self.step(Input::Seen(members), out);
            }
            Input::Seen(workers) => {
                let before = self.universe.len();
                self.universe.extend(workers);
                if self.universe.len() > before {
                    out.push(Output::Store(self.universe()));
                    if self.settled {
                        out.push(Output::Grown);
                    }
                }
            }
            Input::Complete => {
                self.complete = true;
                self.settle(out);
            }
            Input::CatchUp(objects) => {
                let others: Vec<WorkerId> = self
                    .universe
                    .iter()
                    .copied()
                    .filter(|&w| w != self.me)
                    .collect();
                let Some(c) = self.catch_up.as_mut().filter(|c| c.pending.is_none()) else {
                    return;
                };
                c.pending = Some(
                    objects
                        .iter()
                        .flat_map(|o| others.iter().map(move |&w| (o.clone(), w)))
                        .collect(),
                );
                self.resend = Every::new(RESEND_TICKS);
                self.resend.tick();
                self.ask(out);
                self.learned(out);
            }
            Input::Tick => {
                if self.resend.tick() {
                    self.ask(out);
                }
            }
            Input::Listed {
                id,
                from,
                object,
                pins,
                complete,
            } => {
                let Some(c) = self.catch_up.as_mut() else {
                    return;
                };
                let Some(pending) = c.pending.as_mut() else {
                    return;
                };
                if id != self.listing || c.learned {
                    return;
                }
                match &object {
                    Object::Register(name) => {
                        if !complete || !pending.remove(&(object.clone(), from)) {
                            return;
                        }
                        // Sets only grow: the widest is the newest. Every
                        // replica pinned to a set a growth reached knows it.
                        for (key, named) in pins {
                            let widest = c.widest.entry((name.clone(), key)).or_default();
                            if named.set.len() > widest.set.len() {
                                *widest = named;
                            } else if named.set == widest.set {
                                widest.grown |= named.grown;
                            }
                        }
                    }
                    Object::Hold(name) => {
                        if !pending.remove(&(object.clone(), from)) {
                            return;
                        }
                        if let Some((_, PinnedSet { set, .. })) =
                            pins.into_iter().find(|(_, l)| !l.set.is_empty())
                        {
                            self.named
                                .entry(name.clone())
                                .or_default()
                                .push((from, set.clone()));
                            // Its voters are seen: one that comes back
                            // without state is known by them.
                            self.step(Input::Seen(set), out);
                        }
                    }
                }
                self.learned(out);
            }
            Input::Stored => {
                if self.catch_up.as_ref().is_some_and(|c| c.learned) {
                    self.catch_up = None;
                    self.settle(out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use noxerve_machine::run;

    use super::*;

    fn hold(name: &str) -> Object {
        Object::Hold(name.to_string())
    }

    fn register(name: &str) -> Object {
        Object::Register(name.to_string())
    }

    #[test]
    fn a_worker_with_state_settles_when_its_first_view_is_complete() {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3], false);
        let trace = run(&mut m, [Input::Seen(vec![1, 2]), Input::Complete]);
        assert_eq!(trace, vec![vec![], vec![Output::Settled]]);
        // A worker seen after that grows the universe.
        let trace = run(&mut m, [Input::Seen(vec![4])]);
        assert_eq!(
            trace,
            vec![vec![Output::Store(vec![1, 2, 3, 4]), Output::Grown]]
        );
    }

    #[test]
    fn a_worker_that_catches_up_settles_once_every_worker_answered_and_it_stored() {
        let mut m = Pins::new(1, 7);
        m.restore([], true);
        let objects = vec![register("r"), hold("h")];
        let mut out = Vec::new();
        m.step(Input::Seen(vec![2, 3]), &mut out);
        m.step(Input::Complete, &mut out);
        assert!(!m.is_settled() && m.is_catching_up());
        out.clear();
        m.step(Input::CatchUp(objects), &mut out);
        assert_eq!(out.len(), 4, "{out:?}");
        let listed = |from, object, pins, complete| Input::Listed {
            id: 7,
            from,
            object,
            pins,
            complete,
        };
        let trace = run(
            &mut m,
            [
                // A worker that lost its state lists nothing it can vouch
                // for: asked again.
                listed(2, register("r"), vec![], false),
                listed(
                    2,
                    register("r"),
                    vec![(b"k".to_vec(), first(vec![2]))],
                    true,
                ),
                listed(
                    3,
                    register("r"),
                    vec![(b"k".to_vec(), grown(vec![2, 3]))],
                    true,
                ),
                listed(2, hold("h"), vec![(Vec::new(), first(vec![2]))], true),
                // Another listing's answer counts for nothing.
                Input::Listed {
                    id: 6,
                    from: 3,
                    object: hold("h"),
                    pins: vec![(Vec::new(), first(vec![3]))],
                    complete: true,
                },
                listed(3, hold("h"), vec![], true),
            ],
        );
        let learned = BTreeMap::from([(("r".to_string(), b"k".to_vec()), grown(vec![2, 3]))]);
        assert_eq!(
            trace,
            vec![
                vec![],
                vec![],
                vec![],
                vec![],
                vec![],
                vec![Output::Learned(learned)]
            ]
        );
        assert_eq!(m.named("h"), &[(2, vec![2])]);
        assert!(!m.is_settled());
        assert_eq!(run(&mut m, [Input::Stored]), vec![vec![Output::Settled]]);
        assert!(!m.is_catching_up());
    }

    #[test]
    fn a_catch_up_asks_again_on_the_pacer_until_answered() {
        let mut m = Pins::new(1, 7);
        m.restore([2], true);
        let mut out = Vec::new();
        m.step(Input::CatchUp(vec![hold("h")]), &mut out);
        assert_eq!(out.len(), 1);
        let ticks: Vec<usize> = (0..2 * RESEND_TICKS)
            .map(|_| {
                let mut out = Vec::new();
                m.step(Input::Tick, &mut out);
                out.len()
            })
            .collect();
        assert_eq!(ticks.iter().sum::<usize>(), 2);
    }

    fn first(set: Vec<WorkerId>) -> PinnedSet {
        PinnedSet::first(set)
    }

    fn grown(set: Vec<WorkerId>) -> PinnedSet {
        PinnedSet { set, grown: true }
    }

    /// Inputs drawn from `seed` by a fixed rule.
    fn inputs(seed: u64, n: usize) -> Vec<Input> {
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut next = move |m: u64| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) % m
        };
        let objects = [register("r"), hold("h")];
        (0..n)
            .map(|_| match next(8) {
                0 => Input::Seen(vec![next(5) + 1, next(5) + 1]),
                7 => Input::View(vec![1, next(5) + 1]),
                1 => Input::Complete,
                2 => Input::CatchUp(objects.to_vec()),
                3 => Input::Tick,
                4 => Input::Stored,
                _ => {
                    let object = objects[next(2) as usize].clone();
                    let set = (1..=next(4)).collect::<Vec<_>>();
                    Input::Listed {
                        id: 6 + next(2),
                        from: next(5) + 1,
                        object,
                        pins: vec![(
                            vec![next(2) as u8],
                            PinnedSet {
                                set,
                                grown: next(2) == 1,
                            },
                        )],
                        complete: next(3) > 0,
                    }
                }
            })
            .collect()
    }

    fn built() -> Pins {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3], true);
        m
    }

    #[test]
    fn the_machine_keeps_the_laws_of_every_state_machine() {
        for seed in 0..200 {
            let inputs = inputs(seed, 40);
            noxerve_machine::law::determinism(built, &inputs).unwrap();
            noxerve_machine::law::whole_state(built(), &inputs).unwrap();
        }
    }

    #[test]
    fn a_worker_alone_catches_up_at_once() {
        let mut m = Pins::new(1, 7);
        m.restore([], true);
        let trace = run(
            &mut m,
            [
                Input::CatchUp(vec![hold("h")]),
                Input::Stored,
                Input::Complete,
            ],
        );
        assert_eq!(
            trace,
            vec![
                vec![Output::Learned(BTreeMap::new())],
                vec![],
                vec![Output::Settled]
            ]
        );
    }
}
