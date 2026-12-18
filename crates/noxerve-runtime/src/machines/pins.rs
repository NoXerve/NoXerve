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
//! 2. A worker that came since started without state, and learns every pin
//!    from every worker it hears of before it answers or chooses: it
//!    catches up (below).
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
//! **Catching up.** Given [`Input::CatchUp`], the machine asks the members
//! its join answer listed for their pins of each object, then every worker
//! that enters its view, and every worker in the view of one that
//! answered, again every [`RESEND_TICKS`] ticks of the pacer, until each
//! has answered. A worker that is asked adds the asker to its universe
//! first ([`Input::Asked`]), and only then reads its pins, after every
//! first pin it was storing. Its answer names its universe, which the asker
//! adds to its own, and its view. The answer is complete only once every
//! **newcomer**, another worker that asked and is not in the view yet, has
//! entered the view or is gone, its links closed. A link that closes takes
//! back the answer that came over it: that worker is asked again, unless
//! the complete first view no longer holds it. Once every worker asked has
//! answered, the machine gives
//! [`Output::Learned`], and once the driver stored that, [`Input::Stored`],
//! the worker has caught up.
//!
//! **Why two first sets never meet.** Take two workers that joined one
//! group. Each asked the member that admitted it, that member's own, and so
//! on to the founder, so both asked some worker D. Say C asked D after B
//! did. D names B to C, in its view or by not completing its answer before
//! B is there, and C asks B. So of any two that caught up one, C, asked
//! the other, B. If B had pinned a first set by then, B named it to C; if
//! not, B had C in its universe, and every first set B accepts later is
//! placed with C in view, as C's own are with B in view.
//!
//! What this does not cover: a pin only workers that are down hold. A
//! worker that left the view is named, and placed over, but not waited for:
//! one that is gone for good would keep every later worker from settling.
//!
//! **After a loss.** A worker that lost its state may have held a pin that
//! only a worker that is down knows as well. So it keeps the workers it
//! knows of and has not **heard** since the loss, those whose complete
//! answer it never got, also across restarts ([`Pins::unheard`]). It asks
//! each as it enters the view, and takes the pins it names
//! ([`Output::Told`]); until then it accepts no first set whose other
//! quorum members it has not heard ([`Pins::withholds`]). If the object was
//! used before the loss, a quorum of its first set held it: one of those
//! was heard, and named it, or the set is withheld.
//!
//! Two workers that lost their state and ask each other would wait for
//! each other for ever. The answer of a worker that lost its state, and
//! has not caught up, says so. For another that did too it counts as that
//! of a worker that is down: it goes on, and asks again.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::pacer::Every;

/// The ticks of the pacer between two askings of a catch-up's listings:
/// those between two resends of a register operation.
pub(crate) const RESEND_TICKS: u64 = crate::replicas::RESEND_TICKS;

/// An object whose set is pinned: a register object or a hold, by name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Object {
    /// The register object of this name: a pin per key.
    Register(String),
    /// The hold of this name: one voter set.
    Hold(String),
}

/// A register key: its object's name and the key.
pub(crate) type Key = (String, Vec<u8>);

/// A set of workers, and the worker that named it.
pub(crate) type NamedSet = (WorkerId, PinnedSet);

/// One input to the `pins` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The members of a new view: seen, and the workers a set grows to.
    View(Vec<WorkerId>),
    /// Workers seen otherwise: the members of a set a request names, or a
    /// worker that asked for a listing.
    Seen(Vec<WorkerId>),
    /// A worker asked for a listing. Given before the pins the answer names
    /// are read.
    Asked(WorkerId),
    /// The last link to this worker closed.
    Gone(WorkerId),
    /// The first view is complete.
    Complete,
    /// Catch up on the pins of `objects`. Given once, to a worker that
    /// started without state. `members` are the workers its join answer
    /// listed; without any, it asks every worker it knows.
    CatchUp {
        /// What to learn the pins of.
        objects: Vec<Object>,
        /// The workers to ask first.
        members: Vec<WorkerId>,
        /// This worker lost the state it had: it may have been pinned.
        lost: bool,
    },
    /// The driver stored the pins of this object that this worker named
    /// ([`Output::Told`]).
    Took(WorkerId, Object),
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
        /// The universe of the worker that answered.
        universe: Vec<WorkerId>,
        /// Its view.
        view: Vec<WorkerId>,
        /// Whether the answer is complete: false from a worker that lost
        /// its state and has not caught up, and while the worker that
        /// answered waits for a newcomer ([`Pins::awaits_newcomer`]).
        complete: bool,
        /// Whether the worker that answered lost its state and has not
        /// caught up.
        lost: bool,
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
    /// Every worker answered: for each register key listed, the set it is
    /// pinned to. Store each key's replica, and each hold's voter set
    /// ([`Pins::hold_set`]), then give [`Input::Stored`].
    Learned(BTreeMap<Key, Learned>),
    /// After the catch-up, worker `from`, not heard since this worker lost
    /// its state, named these pins of `object`: store a replica for each
    /// key that has none, then give [`Input::Took`].
    Told {
        /// Who named them.
        from: WorkerId,
        /// What of.
        object: Object,
        /// The pins, by key.
        pins: Vec<(Vec<u8>, PinnedSet)>,
    },
    /// These workers are not heard since this worker lost its state: store
    /// them.
    Unheard(Vec<WorkerId>),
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
    /// The set it grew from, sorted; empty for a first set.
    pub(crate) from: Vec<WorkerId>,
    /// Whether the worker that named it is pinned to it. One that is not
    /// learned it of another, and counts in no quorum of it.
    pub(crate) pinned: bool,
    /// The set that a growth of it seals, sorted; empty if the worker that
    /// named it sealed none, and for a hold, whose voters recover whatever
    /// was named.
    pub(crate) sealed: Vec<WorkerId>,
}

/// What a catch-up learned of a register key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Learned {
    /// The set it is pinned to ([`Pins::set_of`]).
    pub(crate) pin: PinnedSet,
    /// If that is a first set: the other first sets named. Only the replica
    /// of a worker that lost its state needs them, to tell which of them it
    /// was on (`noxerve_replication::sets`).
    pub(crate) rivals: Vec<Vec<WorkerId>>,
    /// This worker lost its state and may have held a replica of the key:
    /// someone named a set that holds it, or somebody is not heard yet. A
    /// growth installs a set only once a quorum of the one before sealed it,
    /// so with everyone heard, a set that held this worker was named.
    pub(crate) lost: bool,
}

impl Learned {
    fn new(pin: PinnedSet, named: &[NamedSet], lost: bool) -> Self {
        let first = |p: &&PinnedSet| !pin.is_grown() && !p.is_grown() && p.set != pin.set;
        let rivals: BTreeSet<_> = (named.iter().map(|(_, p)| p).filter(first))
            .map(|p| p.set.clone())
            .filter(|set| !set.is_empty())
            .collect();
        Self {
            rivals: rivals.into_iter().collect(),
            lost,
            pin,
        }
    }
}

impl PinnedSet {
    /// Whether a growth reached it.
    fn is_grown(&self) -> bool {
        !self.from.is_empty()
    }

    /// Whether `worker` is in it, or in the set that a growth of it seals.
    pub(crate) fn holds(&self, worker: WorkerId) -> bool {
        self.set.contains(&worker) || self.sealed.contains(&worker)
    }

    /// A set no growth reached, named by a worker pinned to it.
    pub(crate) fn first(set: Vec<WorkerId>) -> Self {
        Self {
            set,
            pinned: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct CatchUp {
    /// The listings not answered yet, by object and worker; `None` before
    /// [`Input::CatchUp`].
    pending: Option<BTreeSet<(Object, WorkerId)>>,
    /// Those that answered, and whose links closed since.
    again: BTreeSet<WorkerId>,
    /// Per register key, the sets named, and by whom.
    listed: BTreeMap<Key, Vec<NamedSet>>,
    /// [`Output::Learned`] was given.
    learned: bool,
}

/// The `pins` state machine. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Pins {
    me: WorkerId,
    universe: BTreeSet<WorkerId>,
    /// The members of the current view.
    view: BTreeSet<WorkerId>,
    /// The workers that asked for a listing and have not entered the view.
    newcomers: BTreeSet<WorkerId>,
    /// While this worker catches up.
    catch_up: Option<CatchUp>,
    /// The workers it asked as it caught up.
    asked: BTreeSet<WorkerId>,
    /// Of those, the ones that answered in full.
    heard: BTreeSet<WorkerId>,
    /// This worker lost the state it had before it caught up.
    lost: bool,
    /// The objects whose pins it learns.
    objects: Vec<Object>,
    /// The workers it has not heard since it lost its state, each with the
    /// objects it has not named the pins of.
    unheard: BTreeMap<WorkerId, BTreeSet<Object>>,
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
            newcomers: BTreeSet::new(),
            catch_up: None,
            asked: BTreeSet::new(),
            heard: BTreeSet::new(),
            lost: false,
            objects: Vec::new(),
            unheard: BTreeMap::new(),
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

    /// Takes in the workers a run before had not heard since it lost its
    /// state, and the `objects` whose pins they are asked for: part of
    /// building the machine, as [`restore`](Self::restore).
    pub(crate) fn restore_unheard(
        &mut self,
        objects: Vec<Object>,
        unheard: impl IntoIterator<Item = WorkerId>,
    ) {
        for worker in unheard {
            let owed = objects.iter().cloned().collect();
            self.unheard.insert(worker, owed);
        }
        self.objects = objects;
    }

    /// The workers this one has not heard since it lost its state, sorted.
    pub(crate) fn unheard(&self) -> Vec<WorkerId> {
        self.unheard.keys().copied().collect()
    }

    /// Whether this worker, which holds no pin of an object, may have held
    /// one to `set` before it lost its state: with it, those of `set` that
    /// it has not heard since make a quorum.
    pub(crate) fn withholds(&self, set: &[WorkerId]) -> bool {
        let unheard = set.iter().filter(|w| self.unheard.contains_key(w));
        unheard.count() >= (set.len() / 2).max(1)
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

    /// Whether `worker` is in the universe.
    pub(crate) fn has_seen(&self, worker: WorkerId) -> bool {
        self.universe.contains(&worker)
    }

    /// The universe, sorted.
    pub(crate) fn universe(&self) -> Vec<WorkerId> {
        self.universe.iter().copied().collect()
    }

    /// Whether this worker still waits for an answer of `worker`.
    #[cfg(test)]
    pub(super) fn asks(&self, worker: WorkerId) -> bool {
        self.catch_up
            .as_ref()
            .and_then(|c| c.pending.as_ref())
            .is_some_and(|p| p.iter().any(|(_, w)| *w == worker))
    }

    /// Forgets what this worker learned as it caught up, which nothing here
    /// reads once the driver stored it: worlds that differ only in it are
    /// one to a search.
    #[cfg(test)]
    pub(super) fn forget_catch_up(&mut self) {
        if self.catch_up.is_none() {
            self.named.clear();
            self.asked.clear();
            self.heard.clear();
            self.resend = Every::new(RESEND_TICKS);
        }
    }

    /// Whether `worker` is in the view.
    #[cfg(test)]
    pub(super) fn sees(&self, worker: WorkerId) -> bool {
        self.view.contains(&worker)
    }

    /// The current view, sorted.
    pub(crate) fn view(&self) -> Vec<WorkerId> {
        self.view.iter().copied().collect()
    }

    /// Whether an answer to `asker` is not complete yet: another worker
    /// asked, and is neither in the view yet nor gone.
    pub(crate) fn awaits_newcomer(&self, asker: WorkerId) -> bool {
        self.newcomers.iter().any(|&w| w != asker)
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

    /// Asks `workers`, of those not heard since the loss, for the pins they
    /// have not named, once this worker caught up.
    fn ask_unheard(&self, workers: &BTreeSet<WorkerId>, out: &mut Vec<Output>) {
        if self.catch_up.is_some() {
            return;
        }
        for (to, owed) in &self.unheard {
            for object in owed.iter().filter(|_| workers.contains(to)) {
                out.push(Output::Ask {
                    id: self.listing,
                    to: *to,
                    object: object.clone(),
                });
            }
        }
    }

    fn ask(&self, out: &mut Vec<Output>) {
        let Some(pending) = self.catch_up.as_ref().and_then(|c| c.pending.as_ref()) else {
            return self.ask_unheard(&self.view, out);
        };
        for (object, to) in pending {
            out.push(Output::Ask {
                id: self.listing,
                to: *to,
                object: object.clone(),
            });
        }
    }

    /// Asks `workers` too, those not asked yet, while this worker catches
    /// up.
    fn ask_also(&mut self, workers: &[WorkerId], out: &mut Vec<Output>) {
        let me = self.me;
        let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned) else {
            return;
        };
        let Some(pending) = c.pending.as_mut() else {
            return;
        };
        for &to in workers {
            if to == me || !self.asked.insert(to) {
                continue;
            }
            for object in &self.objects {
                pending.insert((object.clone(), to));
                out.push(Output::Ask {
                    id: self.listing,
                    to,
                    object: object.clone(),
                });
            }
        }
    }

    /// Takes in the voter set of hold `name` that worker `from` named, if
    /// it named one.
    fn name_hold(
        &mut self,
        name: &str,
        from: WorkerId,
        pins: &[(Vec<u8>, PinnedSet)],
        out: &mut Vec<Output>,
    ) {
        let Some((_, set)) = pins.iter().find(|(_, p)| !p.set.is_empty()) else {
            return;
        };
        let named = self.named.entry(name.to_string()).or_default();
        named.retain(|(w, _)| *w != from);
        named.push((from, set.clone()));
        // Its voters are seen: one that comes back without state is known
        // by them.
        self.step(Input::Seen(set.set.clone()), out);
    }

    fn learned(&mut self, out: &mut Vec<Output>) {
        let (view, complete) = (&self.view, self.complete);
        let Some(c) = self.catch_up.as_mut() else {
            return;
        };
        // One that answered, and then left for good, is not asked again.
        let waits = |p: &BTreeSet<(Object, WorkerId)>| {
            p.iter()
                .any(|(_, w)| !complete || view.contains(w) || !c.again.contains(w))
        };
        if c.learned || c.pending.as_ref().is_none_or(waits) {
            return;
        }
        c.learned = true;
        if self.lost && !self.objects.is_empty() {
            let others = self.universe.iter().filter(|w| **w != self.me);
            let unheard = others.filter(|w| !self.heard.contains(w));
            let owed: BTreeSet<Object> = self.objects.iter().cloned().collect();
            self.unheard = unheard.map(|w| (*w, owed.clone())).collect();
        }
        let Some(c) = self.catch_up.as_ref() else {
            return;
        };
        let sets = c
            .listed
            .iter()
            .filter_map(|(k, named)| {
                let held = named.iter().any(|(_, p)| p.holds(self.me));
                let lost = self.lost && (held || !self.unheard.is_empty());
                Some((k.clone(), Learned::new(self.set_of(named)?, named, lost)))
            })
            .collect();
        out.push(Output::Learned(sets));
    }

    /// The set an object is pinned to, of those `named` for it as this
    /// worker caught up, each by a worker pinned to it or that used it.
    ///
    /// A set a growth reached is newer than every set it did not, and the
    /// widest is the newest. Among first sets, more than one can be named:
    /// a member pins the set it grants itself before it learns of another,
    /// and then uses the other. One that a majority of its own members named
    /// is the object's; two of those are the object's before and after a
    /// move, and the widest is the newest. Else, one that a majority of its
    /// members may be pinned to, counting those that were not heard, and
    /// this worker if it lost its state, may be in use: one without this
    /// worker first, since a wrong choice counts in no quorum of it.
    ///
    /// A set that only this worker's own vote could bring to a majority is
    /// not in use, and no pin: this worker accepts a first set by rule 3,
    /// with everyone it heard of in view. Taking one here could complete a
    /// set placed without some of them, while they complete another.
    pub(crate) fn set_of(&self, named: &[NamedSet]) -> Option<PinnedSet> {
        let widest = |sets: Vec<&PinnedSet>| {
            sets.into_iter()
                .max_by(|a, b| {
                    let by = |p: &PinnedSet| p.set.len();
                    by(a).cmp(&by(b)).then_with(|| b.set.cmp(&a.set))
                })
                .cloned()
        };
        if let Some(p) = widest(
            named
                .iter()
                .map(|(_, p)| p)
                .filter(|p| p.is_grown())
                .collect(),
        ) {
            return Some(p);
        }
        let pinned = |p: &PinnedSet| {
            named
                .iter()
                .filter(|(w, n)| n.pinned && n.set == p.set && p.set.contains(w))
                .count()
        };
        let unknown = |p: &PinnedSet| {
            p.set
                .iter()
                .filter(|&&w| match w == self.me {
                    true => self.lost,
                    false => !self.heard.contains(&w),
                })
                .count()
        };
        let majority = |p: &PinnedSet, n: usize| n > p.set.len() / 2;
        let of = |keep: &dyn Fn(&PinnedSet) -> bool| {
            widest(named.iter().map(|(_, p)| p).filter(|p| keep(p)).collect())
        };
        let possible = |p: &PinnedSet| majority(p, pinned(p) + unknown(p));
        of(&|p| majority(p, pinned(p)))
            .or_else(|| of(&|p| possible(p) && !p.set.contains(&self.me)))
            .or_else(|| of(&possible))
    }

    /// The voter set of hold `name`, of those the workers `scope` takes
    /// named as this worker caught up.
    pub(crate) fn hold_set(
        &self,
        name: &str,
        scope: impl Fn(WorkerId) -> bool,
    ) -> Option<Vec<WorkerId>> {
        let mut named = self.named(name).to_vec();
        named.retain(|(w, _)| scope(*w));
        self.set_of(&named).map(|p| p.set)
    }

    /// Every set that the workers `scope` takes named for hold `name`.
    pub(crate) fn hold_named(
        &self,
        name: &str,
        scope: impl Fn(WorkerId) -> bool,
    ) -> BTreeSet<(Vec<WorkerId>, Vec<WorkerId>)> {
        let named = self.named(name).iter().filter(|(w, _)| scope(*w));
        named
            .map(|(_, p)| (p.set.clone(), p.from.clone()))
            .collect()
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
                let now = members.iter().copied().collect();
                let before = std::mem::replace(&mut self.view, now);
                self.newcomers.retain(|w| !self.view.contains(w));
                let entered: BTreeSet<_> = members.iter().copied().collect();
                let entered = &entered - &before;
                self.step(Input::Seen(members.clone()), out);
                self.ask_also(&members, out);
                self.ask_unheard(&entered, out);
                self.learned(out);
            }
            Input::Took(worker, object) => {
                let Some(owed) = self.unheard.get_mut(&worker) else {
                    return;
                };
                owed.remove(&object);
                if owed.is_empty() {
                    self.unheard.remove(&worker);
                    out.push(Output::Unheard(self.unheard()));
                }
            }
            Input::Asked(worker) => {
                if !self.view.contains(&worker) {
                    self.newcomers.insert(worker);
                }
                self.step(Input::Seen(vec![worker]), out);
            }
            Input::Gone(worker) => {
                self.newcomers.remove(&worker);
                if let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned)
                    && self.asked.contains(&worker)
                    && let Some(pending) = c.pending.as_mut()
                    && !pending.iter().any(|(_, w)| *w == worker)
                {
                    c.again.insert(worker);
                    for object in &self.objects {
                        pending.insert((object.clone(), worker));
                    }
                    self.learned(out);
                }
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
                self.learned(out);
                self.settle(out);
            }
            Input::CatchUp {
                objects,
                members,
                lost,
            } => {
                let Some(c) = self.catch_up.as_mut().filter(|c| c.pending.is_none()) else {
                    return;
                };
                c.pending = Some(BTreeSet::new());
                self.objects = objects;
                self.lost = lost;
                self.resend = Every::new(RESEND_TICKS);
                self.resend.tick();
                let mut first = if members.is_empty() {
                    self.universe()
                } else {
                    members.clone()
                };
                first.extend(self.view());
                self.step(Input::Seen(members), out);
                self.ask_also(&first, out);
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
                universe,
                view,
                complete,
                lost,
            } => {
                let Some(c) = self.catch_up.as_mut() else {
                    let owed = self.unheard.get(&from);
                    if id == self.listing && owed.is_some_and(|o| o.contains(&object)) {
                        self.step(Input::Seen(universe), out);
                        if complete {
                            if let Object::Hold(name) = &object {
                                self.name_hold(name, from, &pins, out);
                            }
                            out.push(Output::Told { from, object, pins });
                        }
                    }
                    return;
                };
                let Some(pending) = c.pending.as_mut() else {
                    return;
                };
                if id != self.listing
                    || c.learned
                    || !self.asked.contains(&from)
                    || !pending.contains(&(object.clone(), from))
                {
                    return;
                }
                if self.lost && lost {
                    // It knows no more than this worker, and waits for it
                    // as this one would: it counts as one that is down.
                    pending.retain(|(_, w)| *w != from);
                    self.step(Input::Seen(universe), out);
                    self.ask_also(&view, out);
                    self.learned(out);
                    return;
                }
                if !complete {
                    // Asked again; whom it knows is known from now on.
                    self.step(Input::Seen(universe), out);
                    self.ask_also(&view, out);
                    return;
                }
                pending.remove(&(object.clone(), from));
                if !pending.iter().any(|(_, w)| *w == from) {
                    self.heard.insert(from);
                }
                match &object {
                    Object::Register(name) => {
                        for ((n, _), named) in &mut c.listed {
                            if n == name {
                                named.retain(|(w, _)| *w != from);
                            }
                        }
                        for (key, set) in pins {
                            c.listed
                                .entry((name.clone(), key))
                                .or_default()
                                .push((from, set));
                        }
                    }
                    Object::Hold(name) => {
                        self.name_hold(name, from, &pins, out);
                    }
                }
                self.step(Input::Seen(universe), out);
                self.ask_also(&view, out);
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

    fn catch_up(objects: Vec<Object>) -> Input {
        Input::CatchUp {
            objects,
            members: vec![],
            lost: false,
        }
    }

    /// Worker `from`'s answer about hold `h`, which names no set.
    fn answer(from: WorkerId, view: &[WorkerId], complete: bool) -> Input {
        Input::Listed {
            id: 7,
            from,
            object: hold("h"),
            pins: vec![],
            universe: view.to_vec(),
            view: view.to_vec(),
            complete,
            lost: false,
        }
    }

    fn asks(out: &[Output]) -> Vec<WorkerId> {
        out.iter()
            .filter_map(|o| match o {
                Output::Ask { to, .. } => Some(*to),
                _ => None,
            })
            .collect()
    }

    /// The set a joiner takes for an object, of those named for it.
    #[test]
    fn a_joiner_takes_the_set_a_majority_of_its_members_named() {
        let mut m = Pins::new(2, 7);
        m.restore([], true);
        let mut out = Vec::new();
        let asked = Input::CatchUp {
            objects: vec![hold("h")],
            members: vec![1, 3, 4],
            lost: false,
        };
        m.step(asked, &mut out);
        for from in [1, 3, 4] {
            m.step(answer(from, &[], true), &mut out);
        }
        let set = |named: &[(WorkerId, PinnedSet)]| m.set_of(named).map(|p| p.set);
        // Worker 3 pinned a wider set by its own vote alone.
        let wide = first(vec![1, 2, 3]);
        assert_eq!(
            set(&[(1, first(vec![1])), (3, wide.clone())]),
            Some(vec![1])
        );
        // With this worker's vote alone, it would have a majority: it is
        // not in use.
        assert_eq!(set(&[(3, wide.clone())]), None);
        // Worker 1 only learned of the set that worker 3 pinned alone.
        let learned = PinnedSet {
            pinned: false,
            ..wide.clone()
        };
        assert_eq!(set(&[(1, learned), (3, wide.clone())]), None);
        // Worker 9, a member, is down: the set may be in use.
        assert_eq!(set(&[(3, first(vec![3, 4, 9]))]), Some(vec![3, 4, 9]));
        // Worker 4 answered that it has no pin: nobody used the set yet.
        assert_eq!(set(&[(3, first(vec![1, 3, 4]))]), None);
        // After a move, the new set is the wider one; a growth's is newest.
        assert_eq!(
            set(&[
                (1, first(vec![1])),
                (1, first(vec![1, 3, 4])),
                (3, first(vec![1, 3, 4]))
            ]),
            Some(vec![1, 3, 4])
        );
        assert_eq!(
            set(&[(1, first(vec![1])), (3, grown(vec![1, 2, 3]))]),
            Some(vec![1, 2, 3])
        );
    }

    /// Worker `from`'s answer that it lost its state too.
    fn lost_too(from: WorkerId) -> Input {
        match answer(from, &[], false) {
            Input::Listed {
                id,
                from,
                object,
                pins,
                universe,
                view,
                complete,
                ..
            } => Input::Listed {
                id,
                from,
                object,
                pins,
                universe,
                view,
                complete,
                lost: true,
            },
            input => input,
        }
    }

    /// Two workers that lost their state do not wait for each other, and
    /// each asks the other again once it caught up itself. One that joins
    /// waits for both: it can learn of them what nobody else names.
    #[test]
    fn two_workers_that_lost_their_state_do_not_wait_for_each_other() {
        for lost in [true, false] {
            let mut m = Pins::new(1, 7);
            m.restore([2, 3], true);
            let mut out = Vec::new();
            let asked = Input::CatchUp {
                objects: vec![hold("h")],
                members: vec![2, 3],
                lost,
            };
            m.step(asked, &mut out);
            m.step(Input::Complete, &mut out);
            m.step(answer(3, &[], true), &mut out);
            out.clear();
            m.step(lost_too(2), &mut out);
            assert_eq!(matches!(out.first(), Some(Output::Learned(_))), lost);
            assert_eq!(m.unheard(), if lost { vec![2] } else { vec![] });
            if !lost {
                continue;
            }
            m.step(Input::Stored, &mut out);
            out.clear();
            m.step(Input::View(vec![1, 2, 3]), &mut out);
            assert!(matches!(out[..], [Output::Ask { to: 2, .. }]), "{out:?}");
            out.clear();
            m.step(lost_too(2), &mut out);
            assert_eq!(out, []);
            m.step(answer(2, &[], true), &mut out);
            assert!(matches!(out[..], [Output::Told { from: 2, .. }]), "{out:?}");
        }
    }

    /// A worker that lost its state withholds each first set whose quorum
    /// it may have made with workers it has not heard since, also after a
    /// start with state, until each named its pins and they are stored.
    #[test]
    fn a_worker_that_lost_its_state_withholds_the_sets_of_those_it_has_not_heard() {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3, 4], true);
        let mut out = Vec::new();
        let objects = vec![hold("h"), register("r")];
        let asked = Input::CatchUp {
            objects: objects.clone(),
            members: vec![2],
            lost: true,
        };
        m.step(asked, &mut out);
        m.step(Input::Complete, &mut out);
        let told = |from, object| Input::Listed {
            id: 7,
            from,
            object,
            pins: vec![],
            universe: vec![],
            view: vec![],
            complete: true,
            lost: false,
        };
        for object in &objects {
            m.step(told(2, object.clone()), &mut out);
        }
        m.step(Input::Stored, &mut out);
        let mut again = Pins::new(1, 7);
        again.restore(m.universe(), false);
        again.restore_unheard(objects.clone(), m.unheard());
        for mut m in [m, again] {
            assert_eq!(m.unheard(), [3, 4]);
            assert!(m.withholds(&[1, 2, 3]) && m.withholds(&[1, 3]));
            assert!(m.withholds(&[1, 2, 3, 4, 5]) && !m.withholds(&[1, 2, 3, 5, 6]));
            assert!(!m.withholds(&[1, 2]) && !m.withholds(&[1]));
            let mut out = Vec::new();
            m.step(Input::View(vec![1, 2, 3]), &mut out);
            assert_eq!(out.len(), 2, "{out:?}");
            for object in &objects {
                assert!(m.withholds(&[1, 2, 3]));
                m.step(told(3, object.clone()), &mut out);
                m.step(Input::Took(3, object.clone()), &mut out);
            }
            assert_eq!(out.last(), Some(&Output::Unheard(vec![4])));
            assert!(!m.withholds(&[1, 2, 3]) && m.withholds(&[1, 2, 4]));
        }
    }

    /// A worker that catches up asks everyone in the view of one that
    /// answered, and takes an incomplete answer only for whom it names.
    #[test]
    fn a_worker_that_catches_up_asks_everyone_it_hears_of() {
        let mut m = Pins::new(1, 7);
        m.restore([2], true);
        let mut out = Vec::new();
        m.step(Input::Complete, &mut out);
        m.step(catch_up(vec![hold("h")]), &mut out);
        assert_eq!(asks(&out), [2]);
        out.clear();
        m.step(answer(2, &[2, 3], false), &mut out);
        assert_eq!(asks(&out), [3]);
        assert_eq!(m.universe(), [1, 2, 3]);
        out.clear();
        m.step(answer(3, &[2, 3], true), &mut out);
        assert_eq!(out, [], "worker 2 has not answered in full");
        m.step(answer(2, &[2, 3], true), &mut out);
        assert_eq!(out, [Output::Learned(BTreeMap::new())]);
    }

    /// An answer whose link closed is asked for again, unless its worker
    /// left the view for good; one a worker never gave is waited for.
    #[test]
    fn a_link_that_closes_takes_its_answer_back() {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3], true);
        let mut out = Vec::new();
        m.step(Input::View(vec![1, 2, 3]), &mut out);
        m.step(catch_up(vec![hold("h")]), &mut out);
        m.step(answer(2, &[1, 2, 3], true), &mut out);
        m.step(Input::Gone(2), &mut out);
        m.step(answer(3, &[1, 2, 3], true), &mut out);
        out.clear();
        m.step(Input::Complete, &mut out);
        assert_eq!(out, [], "worker 2's answer is taken back");
        m.step(Input::View(vec![1, 3]), &mut out);
        assert_eq!(out, [Output::Learned(BTreeMap::new())]);
    }

    /// An answer waits for a newcomer until it enters the view or its
    /// links close.
    #[test]
    fn an_answer_waits_for_a_newcomer_until_it_is_in_view_or_gone() {
        let mut m = Pins::new(1, 7);
        let mut out = Vec::new();
        m.step(Input::Asked(2), &mut out);
        assert!(!m.awaits_newcomer(2) && m.awaits_newcomer(3));
        m.step(Input::View(vec![1, 2]), &mut out);
        assert!(!m.awaits_newcomer(3));
        m.step(Input::Asked(4), &mut out);
        assert!(m.awaits_newcomer(3));
        m.step(Input::Gone(4), &mut out);
        assert!(!m.awaits_newcomer(3));
        assert_eq!(m.universe(), [1, 2, 4]);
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
        m.step(catch_up(objects), &mut out);
        assert_eq!(out.len(), 4, "{out:?}");
        let listed = |from, object, pins, complete| Input::Listed {
            id: 7,
            from,
            object,
            pins,
            universe: vec![2, 3],
            view: vec![2, 3],
            complete,
            lost: false,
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
                    universe: vec![3],
                    view: vec![3],
                    complete: true,
                    lost: false,
                },
                listed(3, hold("h"), vec![], true),
            ],
        );
        let learned = BTreeMap::from([(
            ("r".to_string(), b"k".to_vec()),
            Learned::new(grown(vec![2, 3]), &[], false),
        )]);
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
        assert_eq!(m.named("h"), &[(2, first(vec![2]))]);
        assert!(!m.is_settled());
        assert_eq!(run(&mut m, [Input::Stored]), vec![vec![Output::Settled]]);
        assert!(!m.is_catching_up());
    }

    #[test]
    fn a_catch_up_asks_again_on_the_pacer_until_answered() {
        let mut m = Pins::new(1, 7);
        m.restore([2], true);
        let mut out = Vec::new();
        m.step(catch_up(vec![hold("h")]), &mut out);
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

    /// `set`, grown from its first member.
    fn grown(set: Vec<WorkerId>) -> PinnedSet {
        PinnedSet {
            from: vec![set[0]],
            ..PinnedSet::first(set)
        }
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
            .map(|_| match next(16) {
                0 => Input::Seen(vec![next(5) + 1, next(5) + 1]),
                7 => Input::View(vec![1, next(5) + 1]),
                1 => Input::Complete,
                2 => Input::CatchUp {
                    objects: objects.to_vec(),
                    members: vec![1; next(2) as usize],
                    lost: next(2) == 1,
                },
                8 => Input::Asked(next(5) + 1),
                9 => Input::Gone(next(5) + 1),
                3 => Input::Tick,
                10 => Input::Took(next(5) + 1, objects[next(2) as usize].clone()),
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
                                from: vec![1; next(2) as usize],
                                pinned: next(2) == 1,
                                sealed: vec![1; next(2) as usize],
                            },
                        )],
                        universe: vec![next(6) + 1],
                        view: vec![next(5) + 1],
                        complete: next(3) > 0,
                        lost: false,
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
            [catch_up(vec![hold("h")]), Input::Complete, Input::Stored],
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
