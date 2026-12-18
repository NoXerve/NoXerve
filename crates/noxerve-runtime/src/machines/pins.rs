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
//! its join answer listed for their pins, then every worker that enters its
//! view, and every worker in the view of one that answered, again every
//! [`RESEND_TICKS`] ticks of the pacer, until each has answered. One
//! question covers every object. A worker that is asked adds the asker to
//! its universe before it reads its pins, and answers with the pins it
//! holds, its universe and its view. The answer is complete only once every
//! **newcomer**, another worker that asked and is not in the view yet, has
//! entered the view or is gone, its links closed. A link that closes takes
//! back the answer that came over it: that worker is asked again, unless
//! the complete first view no longer holds it. Once every worker asked has
//! answered, the machine gives [`Output::Learned`], and once the driver
//! stored that, [`Input::Stored`], the worker has caught up.
//!
//! **What it costs.** One question and one answer per worker, whatever the
//! number of objects, and the pins.
//!
//! - *Workers are named once.* Every worker knows about the same others, so
//!   an answer holds only a digest of each list ([`Digests`]). Of those that
//!   give a digest whose list this worker has not taken in, it asks one for
//!   the list ([`Output::AskWorkers`]). The others count once that list has
//!   come. One whose view is another by then is asked for its pins again.
//! - *A pin is named by those that hold it.* A worker that is not in the
//!   set it knows an object to be on, as every worker that joined later,
//!   leaves the pin out if enough of the set is in the view its answer
//!   gives ([`leaves_out`]): the asker waits for each of those too. So a key
//!   costs a join as many entries as it has replicas.
//! - *Pins come in parts.* A worker may hold more than a frame can carry.
//!   Each part is asked for with the last place of the one before. A pin
//!   that a worker takes between two parts is a first set placed with the
//!   asker in its universe, as one taken after the answer is. So an answer
//!   that is not complete keeps its place: asked again, the worker names
//!   only what follows. A worker that lost its state and catches up learns
//!   older pins as well: what it names before that counts for nothing.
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

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::sets::digest;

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

/// Where a pin is: the object, and a register's key; empty for a hold.
/// Answers name pins in this order.
pub(crate) type Place = (Object, Vec<u8>);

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
    /// Catch up. Given once, to a worker that started without state.
    /// `members` are the workers its join answer listed; without any, it
    /// asks every worker it knows.
    CatchUp {
        /// Whether it declares an object that is pinned. If not, it has
        /// nothing to ask.
        declares: bool,
        /// The workers to ask first.
        members: Vec<WorkerId>,
        /// This worker lost the state it had: it may have been pinned.
        lost: bool,
    },
    /// The driver stored the pins that this worker named
    /// ([`Output::Told`]).
    Took(WorkerId),
    /// A tick of the pacer.
    Tick,
    /// Worker `from` answered listing `id`.
    Listed {
        /// The listing's id.
        id: u64,
        /// Who answered.
        from: WorkerId,
        /// The place that the question named ([`Output::Ask`]).
        after: Option<Place>,
        /// Its pins after that place, in order; the first of them if there
        /// is `more`.
        pins: Vec<(Place, PinnedSet)>,
        /// There are more after the last of these. The rest of the answer
        /// comes with the last part.
        more: bool,
        /// Whom it knows; the view is the one its pins were picked by.
        knows: Digests,
        /// Whether the answer is complete: false from a worker that lost
        /// its state and has not caught up, and while the worker that
        /// answered waits for a newcomer ([`Pins::awaits_newcomer`]).
        complete: bool,
        /// Whether the worker that answered lost its state and has not
        /// caught up.
        lost: bool,
    },
    /// Worker `from` named the workers it knows ([`Output::AskWorkers`]).
    Workers {
        /// The listing's id.
        id: u64,
        /// Who named them.
        from: WorkerId,
        /// Its universe, if asked for.
        universe: Option<Vec<WorkerId>>,
        /// Its view, with this worker, if asked for.
        view: Option<Vec<WorkerId>>,
        /// The digest of the losses it recorded, if asked for: the driver
        /// recorded them before it gives this.
        losses: Option<Digest>,
    },
    /// The driver stored what [`Output::Learned`] gave.
    Stored,
}

/// One output of the `pins` state machine, in the order it takes effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The universe grew to these workers: store it.
    Store(Vec<WorkerId>),
    /// Ask worker `to` for its pins, as listing `id`.
    Ask {
        /// The listing's id.
        id: u64,
        /// The worker asked.
        to: WorkerId,
        /// The last place it has named already; `None` before the first.
        after: Option<Place>,
        /// It is to leave no pin out: this worker does not wait for
        /// everyone in its view.
        all: bool,
    },
    /// Ask worker `to` for the lists of workers that its answer to listing
    /// `id` gave the digests of.
    AskWorkers {
        /// The listing's id.
        id: u64,
        /// The worker asked.
        to: WorkerId,
        /// Which of its lists.
        lists: BTreeSet<List>,
    },
    /// Every worker answered: for each register key listed, the set it is
    /// pinned to. Store each key's replica, and each hold's voter set
    /// ([`Pins::hold_set`]), then give [`Input::Stored`].
    Learned(BTreeMap<Key, Learned>),
    /// After the catch-up, worker `from`, not heard since this worker lost
    /// its state, named these pins: store a replica for each key that has
    /// none, then give [`Input::Took`].
    Told {
        /// Who named them.
        from: WorkerId,
        /// The pins, by place.
        pins: BTreeMap<Place, PinnedSet>,
    },
    /// These workers are not heard since this worker lost its state: store
    /// them.
    Unheard(Vec<WorkerId>),
    /// The worker is settled: a first set may be chosen now.
    Settled,
    /// The universe grew after the worker settled.
    Grown,
}

/// A digest of a list of workers (`noxerve_replication::sets::digest`).
pub(crate) type Digest = [u8; 16];

/// One of the lists of workers that a worker keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum List {
    /// Its universe.
    Universe,
    /// Its view, with the worker that asks.
    View,
    /// The workers it knows to have lost their state, and when.
    Losses,
}

/// Whom a worker knows: the digest of each of its lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Digests {
    pub(crate) universe: Digest,
    pub(crate) view: Digest,
    pub(crate) losses: Digest,
}

/// Whether worker `me` leaves the pin to `set` out of an answer, whose view,
/// without the asker, is `view`: it is not in the set, and of those that are
/// so many are in that view that one of them is in every quorum of the set.
/// If the object was ever used on the set, one of them knows it.
pub(crate) fn leaves_out(
    me: WorkerId,
    set: &[WorkerId],
    sealed: &[WorkerId],
    view: impl Fn(WorkerId) -> bool,
) -> bool {
    let there = set.iter().filter(|w| view(**w)).count();
    !set.contains(&me) && !sealed.contains(&me) && there >= set.len() - set.len() / 2
}

/// What a worker that was asked has answered so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Answer {
    /// The last place named.
    after: Option<Place>,
    pins: BTreeMap<Place, PinnedSet>,
    /// The lists of workers that this worker has to take in before the
    /// answer counts.
    needs: BTreeSet<(List, Digest)>,
    /// The last part came.
    whole: bool,
    /// Of a worker that lost its state, as this one did.
    lost: bool,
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
    /// The workers that have not answered; `None` before
    /// [`Input::CatchUp`].
    pending: Option<BTreeSet<WorkerId>>,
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
    /// It declares an object that is pinned.
    declares: bool,
    /// Another worker that lost its state was asked, which this one does not
    /// wait for: nobody may leave a pin out for it.
    all: bool,
    /// The workers it has not heard since it lost its state.
    unheard: BTreeSet<WorkerId>,
    /// The answers that do not count yet, by worker.
    answers: BTreeMap<WorkerId, Answer>,
    /// The lists of workers it took in, by digest.
    taken: BTreeSet<(List, Digest)>,
    /// The lists it asked for, and the one worker asked for each.
    wanted: BTreeMap<(List, Digest), WorkerId>,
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
            declares: false,
            all: false,
            unheard: BTreeSet::new(),
            answers: BTreeMap::new(),
            taken: BTreeSet::new(),
            wanted: BTreeMap::new(),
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
    /// state: part of building the machine, as [`restore`](Self::restore).
    /// Without an object that is pinned (`declares`) they are not asked.
    pub(crate) fn restore_unheard(
        &mut self,
        declares: bool,
        unheard: impl IntoIterator<Item = WorkerId>,
    ) {
        self.unheard.extend(unheard);
        self.declares = declares;
    }

    /// The workers this one has not heard since it lost its state, sorted.
    pub(crate) fn unheard(&self) -> Vec<WorkerId> {
        self.unheard.iter().copied().collect()
    }

    /// Whether this worker, which holds no pin of an object, may have held
    /// one to `set` before it lost its state: with it, those of `set` that
    /// it has not heard since make a quorum.
    pub(crate) fn withholds(&self, set: &[WorkerId]) -> bool {
        let unheard = set.iter().filter(|w| self.unheard.contains(w));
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
            .is_some_and(|p| p.contains(&worker))
    }

    /// The lists it waits for `worker` to name.
    #[cfg(test)]
    pub(super) fn wants(&self, worker: WorkerId) -> BTreeSet<List> {
        let of = self.wanted.iter().filter(|(_, w)| **w == worker);
        of.map(|((list, _), _)| *list).collect()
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
            self.answers.clear();
            self.taken.clear();
            self.wanted.clear();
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

    /// Asks `workers`, of those not heard since the loss, for their pins,
    /// once this worker caught up.
    fn ask_unheard(&self, workers: &BTreeSet<WorkerId>, out: &mut Vec<Output>) {
        if self.catch_up.is_none() && self.declares {
            self.ask_each(self.unheard.intersection(workers), out);
        }
    }

    /// What it asks `worker` for: what follows a place, or everything, and
    /// whether that is to leave no pin out. `None` if its answer is whole.
    pub(super) fn question(&self, worker: WorkerId) -> Option<(Option<Place>, bool)> {
        let answer = self.answers.get(&worker);
        let after = answer.and_then(|a| a.after.clone());
        let all = self.all || self.catch_up.is_none();
        answer.is_none_or(|a| !a.whole).then_some((after, all))
    }

    /// The [`question`](Self::question) of listing `id` that `worker` has
    /// not answered.
    pub(crate) fn open_question(&self, id: u64, worker: WorkerId) -> Option<(Option<Place>, bool)> {
        let waits = id == self.listing && self.waits_for(worker);
        waits.then(|| self.question(worker)).flatten()
    }

    /// Asks each of `workers` for what it has not named yet.
    fn ask_each<'a>(&self, workers: impl Iterator<Item = &'a WorkerId>, out: &mut Vec<Output>) {
        let id = self.listing;
        for &to in workers {
            if let Some((after, all)) = self.question(to) {
                out.push(Output::Ask { id, to, after, all });
            }
        }
    }

    /// Asks everyone again, for all pins: one of those asked is not waited
    /// for, though others left out what it may hold. Until one has answered
    /// again it is not heard, even if it is gone for good.
    fn ask_for_all(&mut self, out: &mut Vec<Output>) {
        self.all = true;
        self.heard.clear();
        self.answers.retain(|_, a| a.lost);
        if let Some(c) = self.catch_up.as_mut()
            && let Some(pending) = c.pending.as_mut()
        {
            for &worker in &self.asked {
                if pending.insert(worker) {
                    c.again.insert(worker);
                }
            }
        }
        self.ask_each(self.asked.iter(), out);
    }

    /// Asks again whoever has not answered.
    fn ask_again(&mut self, out: &mut Vec<Output>) {
        match self.catch_up.as_ref().and_then(|c| c.pending.as_ref()) {
            Some(pending) => self.ask_each(pending.iter(), out),
            None => self.ask_unheard(&self.view, out),
        }
        self.wanted.clear();
        self.count(out);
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
        let asked = &mut self.asked;
        let new: Vec<WorkerId> = (workers.iter().copied())
            .filter(|&to| to != me && asked.insert(to))
            .collect();
        if self.declares {
            pending.extend(&new);
            self.ask_each(new.iter(), out);
        }
    }

    /// Whether this worker waits for an answer of `worker`.
    fn waits_for(&self, worker: WorkerId) -> bool {
        match &self.catch_up {
            None => self.unheard.contains(&worker),
            Some(c) if c.learned => false,
            Some(c) => c.pending.as_ref().is_some_and(|p| p.contains(&worker)),
        }
    }

    /// Whom this worker knows, for an answer to `asker`; `losses` is the
    /// digest of the losses recorded.
    pub(crate) fn digests(&self, asker: WorkerId, losses: Digest) -> Digests {
        Digests {
            universe: digest(self.universe.iter().copied()),
            view: digest(self.view_with(asker)),
            losses,
        }
    }

    /// The current view and `asker`, sorted.
    pub(crate) fn view_with(&self, asker: WorkerId) -> BTreeSet<WorkerId> {
        self.view.iter().copied().chain([asker]).collect()
    }

    /// Counts the whole answers whose workers are all known here, and asks
    /// for the lists that are missing, each of one worker.
    fn count(&mut self, out: &mut Vec<Output>) {
        // Only a worker that catches up asks those in others' views.
        let catching_up = self.catch_up.is_some();
        let asked = self.asked.iter().copied().chain([self.me]);
        let mine = [
            (List::Universe, digest(self.universe.iter().copied())),
            (List::View, digest(asked.collect::<BTreeSet<_>>())),
            (List::Losses, digest([])),
        ];
        let mut ready = Vec::new();
        let mut asks: BTreeMap<WorkerId, BTreeSet<List>> = BTreeMap::new();
        for (&worker, answer) in &self.answers {
            if !answer.whole {
                continue;
            }
            let known = |n: &(List, Digest)| mine.contains(n) || self.taken.contains(n);
            let mut missing = (answer.needs.iter().copied())
                .filter(|n| !known(n) && (catching_up || n.0 != List::View))
                .peekable();
            if missing.peek().is_none() {
                ready.push(worker);
            }
            for wanted in missing {
                if let Entry::Vacant(of) = self.wanted.entry(wanted) {
                    of.insert(worker);
                    asks.entry(worker).or_default().insert(wanted.0);
                }
            }
        }
        let id = self.listing;
        out.extend(
            asks.into_iter()
                .map(|(to, lists)| Output::AskWorkers { id, to, lists }),
        );
        for worker in ready {
            self.heard_of(worker, out);
        }
        self.learned(out);
    }

    /// Takes the answer of `from`, which is whole.
    fn heard_of(&mut self, from: WorkerId, out: &mut Vec<Output>) {
        let Some(answer) = self.answers.remove(&from) else {
            return;
        };
        let holds = |((of, _), set): (&Place, &PinnedSet)| match of {
            Object::Hold(name) => Some((name.clone(), set.clone())),
            Object::Register(_) => None,
        };
        let holds: Vec<_> = answer.pins.iter().filter_map(holds).collect();
        let Some(c) = self.catch_up.as_mut() else {
            for (name, set) in holds {
                self.name_hold(&name, from, set, out);
            }
            out.push(Output::Told {
                from,
                pins: answer.pins,
            });
            return;
        };
        if let Some(pending) = c.pending.as_mut() {
            pending.remove(&from);
        }
        // One that lost its state knows no more than this worker, which
        // did too, and waits for it as this one would: it counts as one
        // that is down.
        if answer.lost {
            return;
        }
        self.heard.insert(from);
        if c.again.remove(&from) {
            for named in c.listed.values_mut() {
                named.retain(|(w, _)| *w != from);
            }
        }
        for ((of, key), set) in answer.pins {
            if let Object::Register(name) = of {
                c.listed.entry((name, key)).or_default().push((from, set));
            }
        }
        for (name, set) in holds {
            self.name_hold(&name, from, set, out);
        }
    }

    /// Takes in the voter set of hold `name` that worker `from` named.
    fn name_hold(&mut self, name: &str, from: WorkerId, set: PinnedSet, out: &mut Vec<Output>) {
        let voters = set.set.clone();
        let named = self.named.entry(name.to_string()).or_default();
        named.retain(|(w, _)| *w != from);
        named.push((from, set));
        // Its voters are seen: one that comes back without state is known
        // by them.
        self.step(Input::Seen(voters), out);
    }

    fn learned(&mut self, out: &mut Vec<Output>) {
        let (view, complete) = (&self.view, self.complete);
        let Some(c) = self.catch_up.as_mut() else {
            return;
        };
        // One that answered, and then left for good, is not asked again.
        let waits = |p: &BTreeSet<WorkerId>| {
            p.iter()
                .any(|w| !complete || view.contains(w) || !c.again.contains(w))
        };
        if c.learned || c.pending.as_ref().is_none_or(waits) {
            return;
        }
        c.learned = true;
        if self.lost && self.declares {
            let others = self.universe.iter().copied().filter(|w| *w != self.me);
            self.unheard = others.filter(|w| !self.heard.contains(w)).collect();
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
            Input::Took(worker) => {
                if self.unheard.remove(&worker) {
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
                self.answers.remove(&worker);
                self.wanted.retain(|_, w| *w != worker);
                if self.declares
                    && let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned)
                    && self.asked.contains(&worker)
                    && let Some(pending) = c.pending.as_mut()
                    && pending.insert(worker)
                {
                    c.again.insert(worker);
                }
                self.count(out);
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
                declares,
                members,
                lost,
            } => {
                let Some(c) = self.catch_up.as_mut().filter(|c| c.pending.is_none()) else {
                    return;
                };
                c.pending = Some(BTreeSet::new());
                self.declares = declares;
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
                    self.ask_again(out);
                }
            }
            Input::Listed {
                id,
                from,
                after,
                pins,
                more,
                knows,
                complete,
                lost,
            } => {
                if id != self.listing || !self.waits_for(from) {
                    return;
                }
                let lost_too = lost && self.lost && self.catch_up.is_some();
                if lost && !lost_too {
                    self.answers.remove(&from);
                    return;
                }
                let answer = self.answers.entry(from).or_default();
                // Two answers to one question count once.
                if answer.whole || answer.after != after {
                    return;
                }
                if let Some((place, _)) = pins.last() {
                    answer.after = Some(place.clone());
                }
                answer.pins.extend(pins);
                answer.lost = lost_too;
                answer.needs.insert((List::View, knows.view));
                if more && answer.after != after {
                    self.ask_each([from].iter(), out);
                } else if !more && (complete || lost_too) {
                    answer.needs.insert((List::Universe, knows.universe));
                    answer.needs.insert((List::Losses, knows.losses));
                    answer.whole = true;
                    if lost_too && !self.all {
                        self.ask_for_all(out);
                    }
                    self.count(out);
                }
            }
            Input::Workers {
                id,
                from,
                universe,
                view,
                losses,
            } => {
                let Some(answer) = self.answers.get_mut(&from).filter(|_| id == self.listing)
                else {
                    return;
                };
                let of = |l: &Option<Vec<WorkerId>>| l.as_ref().map(|l| digest(l.iter().copied()));
                for (list, now) in [
                    (List::Universe, of(&universe)),
                    (List::View, of(&view)),
                    (List::Losses, losses),
                ] {
                    let Some(now) = now else {
                        continue;
                    };
                    self.taken.insert((list, now));
                    self.wanted.retain(|(l, _), w| *l != list || *w != from);
                    // What was in the list its answer gave is in this one.
                    if list != List::View {
                        answer.needs.retain(|(l, _)| *l != list);
                    }
                }
                // Its pins were picked by a view it no longer has.
                if view.is_some()
                    && answer
                        .needs
                        .iter()
                        .any(|n| !self.taken.contains(n) && n.0 == List::View)
                {
                    self.answers.remove(&from);
                    self.ask_each([from].iter(), out);
                }
                self.step(Input::Seen(universe.unwrap_or_default()), out);
                self.ask_also(&view.unwrap_or_default(), out);
                self.count(out);
            }
            Input::Stored => {
                if self.catch_up.as_ref().is_some_and(|c| c.learned) {
                    self.catch_up = None;
                    self.answers.clear();
                    self.settle(out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
