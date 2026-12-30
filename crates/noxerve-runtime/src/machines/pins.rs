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
//! view, and every worker in the view of one that answered. One question
//! covers every object. A worker that is asked adds the asker to its universe before it reads its pins,
//! and answers with the pins it holds, its universe and its view. The
//! answer is complete only once the worker's own first view is complete,
//! and every **newcomer**, another worker that asked and is not in the
//! view yet, has entered the view or is gone, its links closed. A link
//! that closes takes back the answer that came over it: that worker is
//! asked again, unless the complete first view no longer holds it. Once
//! every worker asked has answered, the machine gives
//! [`Output::Learned`], and once the driver stored that, [`Input::Stored`],
//! the worker has caught up.
//!
//! A question that no link took stays unanswered, and is asked again once
//! a link opens or the view changes; an answer that is not complete is
//! completed by a push of the worker that answered (module `unsent`).
//! Nothing is asked again on the pacer.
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
//!   The worker goes on from the last answer it gave, which may answer
//!   another copy of a question, asked again on an event while the first
//!   was on its way, by another view. So the last answer to a place counts
//!   (module `listed`): it takes the place of what came after that place.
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
//! An answer counts until its worker loses its state: the next start knows
//! nothing of who asked. If B asked D, D lost its state, and a worker that
//! B asks later heard of the new start, then it names the loss, and B asks
//! D again ([`Input::Lost`]). If that worker had not heard of it, it had B
//! in its universe when the new start asked it, and names B to D.
//!
//! A crash does not break this. B settles only once its first view is
//! complete, so D has B in view by then, and keeps it there until B is
//! declared dead; C waits until D's answer is complete, and for an
//! answer of B, also while B is down ([`Input::Gone`]).
//!
//! What this does not cover: a pin only workers hold that were declared
//! dead before the asker joined. A worker that left the view is named, and
//! placed over, but not waited for: one that is gone for good would keep
//! every later worker from settling.
//!
//! A worker that leaves on purpose answers every question it holds first,
//! its goodbye says so, and a catch-up waits for it no more
//! ([`Input::Left`]). One that still owes a complete answer says no
//! goodbye, and is waited for as one that is down.
//!
//! A hold's voter that dropped its first pin is in the place of a worker
//! that lost its state, for that hold alone. Its worker hears every worker
//! of its universe again for the hold, the same way ([`Input::Hear`],
//! [`unheard::Gates`]).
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
//! of a worker that is down, and what it names is not taken: it stays not
//! heard (docs/protocol.md, unheard workers). It goes on, and asks again.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::tree::Tree;

pub(crate) use lists::{Asked, Loss, Ranges, loss_tree_of, ranges_of, tree_of};
pub(crate) use named::{
    Digest, Digests, Key, Learned, List, NamedSet, Object, PinnedSet, Place, leaves_out,
};
use unheard::Gates;

mod choice;
mod listed;
mod lists;
mod named;
mod reads;
mod unheard;
mod unsent;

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
    /// This worker answered `asker`, naming the view `view` (the digest of
    /// its view with the asker) as the one its pins were picked by. While
    /// that is its view still, it keeps that view for the asker's fetch
    /// ([`Pins::ranges`]), beside those of the answer's parts before.
    Answered {
        /// Who asked.
        asker: WorkerId,
        /// The view the answer named.
        view: Digest,
        /// Whether the answer begins anew: one to a question that names no
        /// place, and not a push. The views of the answers before it are
        /// no longer kept then.
        fresh: bool,
        /// Whether it is the whole answer: complete, and its last part, or
        /// one that says this worker cannot answer. It ends what this
        /// worker owes the asker, and a push it kept for it.
        whole: bool,
    },
    /// The last link to this worker closed.
    Gone(WorkerId),
    /// This worker left on purpose, and its leave handed over what only
    /// it knew, as it answered every catch-up question it held, or it
    /// would have said no goodbye.
    Left(WorkerId),
    /// This worker lost its state, and started again in this incarnation:
    /// the driver recorded that, as another worker said so.
    Lost(WorkerId, Incarnation),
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
    /// The voter of this hold dropped its first pin (docs/protocol.md,
    /// voter set, rule 7). The worker hears every worker of its universe
    /// again for it, as one that lost its state does for every object.
    Hear(Object),
    /// The question to `worker` was not sent: no link took it.
    Unsent(WorkerId),
    /// A relay that had no place for a stream of this worker has one now,
    /// as a stream of this worker through it ended. Every question that no
    /// link took may go that way, so each is asked again.
    Freed,
    /// A link to `worker` opened.
    Linked(WorkerId),
    /// Membership brought news of `worker`, as of the relays it lists: a
    /// way to it may be there now.
    News(WorkerId),
    /// A link to `worker` closed, and another is open still.
    Closed(WorkerId),
    /// This worker's answer to `asker` was not complete: it sends the
    /// completed one once it can ([`Output::Push`]). `lost`: the answer
    /// said that this worker lost its state, and it waits for this
    /// worker's catch-up ([`Input::Stored`]).
    Incomplete {
        /// Who asked.
        asker: WorkerId,
        /// The start of the asker that asked: its question's id.
        start: Incarnation,
        /// The answer said that this worker lost its state.
        lost: bool,
    },
    /// Worker `from` answered listing `id`.
    Listed {
        /// The listing's id.
        id: u64,
        /// Who answered.
        from: WorkerId,
        /// In which incarnation.
        start: Incarnation,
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
        /// answered waits for a newcomer, or for its own first view
        /// ([`Pins::answers_in_full`]).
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
        /// Ranges of its universe, if asked for.
        universe: Option<Ranges>,
        /// Ranges of its view, with this worker, if asked for.
        view: Option<Ranges>,
        /// Ranges of the losses it recorded, if asked for. The driver
        /// recorded those named before it gives this.
        losses: Option<Ranges<Loss>>,
    },
    /// The driver stored what [`Output::Learned`] gave.
    Stored,
}

/// One output of the `pins` state machine, in the order it takes effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The universe grew by these workers: store them.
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
    /// Ask worker `to` about the lists of workers that its answer to
    /// listing `id` gave the digests of.
    AskWorkers {
        /// The listing's id.
        id: u64,
        /// The worker asked.
        to: WorkerId,
        /// Ranges of its universe.
        universe: Option<Asked>,
        /// Ranges of its view.
        view: Option<Asked>,
        /// Ranges of its losses.
        losses: Option<Asked>,
    },
    /// Every worker answered: for each register key listed, the set it is
    /// pinned to. Store each key's replica, and each hold's voter set
    /// ([`Pins::hold_set`]), then give [`Input::Stored`].
    Learned(BTreeMap<Key, Learned>),
    /// After the catch-up, worker `from`, not heard again, named these
    /// pins of the objects it gates. Store a replica for each key that has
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
    /// The answer to `asker` that was not complete can be now: answer its
    /// last question again, and send that once, if complete.
    Push(WorkerId),
    /// The worker is settled: a first set may be chosen now.
    Settled,
    /// The universe grew after the worker settled.
    Grown,
}

/// What a worker that was asked has answered so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Answer {
    /// The last place named.
    after: Option<Place>,
    /// The part that named it said `more`: the part after it was asked.
    more: bool,
    pins: BTreeMap<Place, PinnedSet>,
    /// The lists of workers that this worker has to take in before the
    /// answer counts.
    needs: BTreeSet<(List, Digest)>,
    /// The last part came.
    whole: bool,
    /// Of a worker that lost its state, as this one did.
    lost: bool,
    /// The incarnation that the worker answered in.
    start: Incarnation,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct CatchUp {
    /// The workers that have not answered; `None` before
    /// [`Input::CatchUp`].
    pending: Option<BTreeSet<WorkerId>>,
    /// Those that answered, and whose links closed since.
    again: BTreeSet<WorkerId>,
    /// Those that cannot answer now: their last answer was not complete,
    /// or of a worker that lost its state, so they wait for others
    /// themselves; or their last link closed.
    cannot: BTreeSet<WorkerId>,
    /// Per register key, the sets named, and by whom.
    listed: BTreeMap<Key, Vec<NamedSet>>,
    /// [`Output::Learned`] was given.
    learned: bool,
}

/// Workers in the order something grew by them, which the driver reads
/// to store only what is new and no step reads. Two machines that differ
/// only in such a log are the same machine to a search.
#[derive(Clone, Debug, Default)]
struct Log(Vec<WorkerId>);

impl PartialEq for Log {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Log {}

impl std::hash::Hash for Log {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

/// The `pins` state machine. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Pins {
    me: WorkerId,
    universe: BTreeSet<WorkerId>,
    /// The universe, as a digest tree.
    universe_tree: Tree<WorkerId>,
    /// The universe, in the order it grew, so that a growth is stored
    /// without the rest.
    grew: Log,
    /// Each worker the catch-up began to wait for, in that order, so that
    /// those it asks are stored without the rest.
    awaited_grew: Log,
    /// The members of the current view.
    view: BTreeSet<WorkerId>,
    /// The view, as a digest tree.
    view_tree: Tree<WorkerId>,
    /// The workers that asked for a listing and have not entered the view.
    newcomers: BTreeSet<WorkerId>,
    /// While this worker catches up.
    catch_up: Option<CatchUp>,
    /// The workers it asked as it caught up.
    asked: BTreeSet<WorkerId>,
    /// Those and itself, as a digest tree: an answer whose view has this
    /// digest names no worker it did not ask.
    asked_tree: Tree<WorkerId>,
    /// Of those, the ones that answered in full, and in which incarnation.
    heard: BTreeMap<WorkerId, Incarnation>,
    /// This worker lost the state it had before it caught up.
    lost: bool,
    /// It declares an object that is pinned.
    declares: bool,
    /// Another worker that lost its state was asked, which this one does not
    /// wait for: nobody may leave a pin out for it.
    all: bool,
    /// The workers it has not heard again, with the objects each gates.
    unheard: BTreeMap<WorkerId, Gates>,
    /// The holds whose voters dropped their first pins, for which each
    /// worker seen later is not heard either.
    hearing: BTreeSet<Object>,
    /// The losses it heard of as it ran: no answer from before one counts.
    losses: BTreeMap<WorkerId, Incarnation>,
    /// The losses recorded, as a digest tree: those of the start before and
    /// those it heard of.
    losses_tree: Tree<Loss>,
    /// The answers that do not count yet, by worker.
    answers: BTreeMap<WorkerId, Answer>,
    /// The lists of workers it took in, by digest.
    taken: BTreeSet<(List, Digest)>,
    /// The lists it fetches, each from one worker that gave its digest.
    wanted: BTreeMap<(List, Digest), lists::Wanted>,
    /// The whole answers that wait for a list, by the list. A worker named
    /// here may have answered again since.
    waiting: BTreeMap<(List, Digest), BTreeSet<WorkerId>>,
    /// The first view is complete.
    complete: bool,
    settled: bool,
    /// Per hold, the voter sets workers named as this worker caught up.
    named: BTreeMap<String, Vec<NamedSet>>,
    /// The id of this worker's listings.
    listing: u64,
    /// The workers it waits for whose question was not sent
    /// ([`Input::Unsent`]), or whose last link closed.
    unsent: BTreeSet<WorkerId>,
    /// The workers a question went to whose outcome is not known, and
    /// whether an event asked them again since.
    sending: BTreeMap<WorkerId, bool>,
    /// The askers this worker's answer to was not complete
    /// ([`Input::Incomplete`]), with the start that asked, and whether that
    /// waits for its catch-up.
    pushes: BTreeMap<WorkerId, (Incarnation, bool)>,
    /// The askers whose question came ([`Input::Asked`]) and whose whole
    /// answer this worker has not posted yet ([`Input::Answered`]), until
    /// their last link closes: what a leave owes before its goodbye.
    owing: BTreeSet<WorkerId>,
    /// The views with the asker by which this worker's answer to each
    /// asker picked its pins, each part and push of it, kept so that the
    /// asker can fetch them after the view changed: for each asker with a
    /// link, those since its last question that began anew, dropped as its
    /// last link closes. Each tree shares all but the nodes that the
    /// view's changes since rebuilt.
    answered_by: BTreeMap<WorkerId, Vec<Tree<WorkerId>>>,
}

impl Pins {
    /// The machine of worker `me`, which knows only itself, and asks its
    /// listings as `listing`.
    pub(crate) fn new(me: WorkerId, listing: u64) -> Self {
        Self {
            me,
            universe: BTreeSet::from([me]),
            universe_tree: tree_of([me]),
            grew: Log(vec![me]),
            awaited_grew: Log::default(),
            view: BTreeSet::from([me]),
            view_tree: tree_of([me]),
            newcomers: BTreeSet::new(),
            catch_up: None,
            asked: BTreeSet::new(),
            asked_tree: tree_of([me]),
            heard: BTreeMap::new(),
            lost: false,
            declares: false,
            all: false,
            unheard: BTreeMap::new(),
            hearing: BTreeSet::new(),
            losses: BTreeMap::new(),
            losses_tree: loss_tree_of([]),
            answers: BTreeMap::new(),
            taken: BTreeSet::new(),
            wanted: BTreeMap::new(),
            waiting: BTreeMap::new(),
            complete: false,
            settled: false,
            named: BTreeMap::new(),
            listing,
            unsent: BTreeSet::new(),
            pushes: BTreeMap::new(),
            owing: BTreeSet::new(),
            sending: BTreeMap::new(),
            answered_by: BTreeMap::new(),
        }
    }

    /// Takes in the universe and the catch-up mark a run before stored:
    /// part of building the machine, before its first step.
    pub(crate) fn restore(
        &mut self,
        universe: impl IntoIterator<Item = WorkerId>,
        catching_up: bool,
    ) {
        for worker in universe {
            self.see(worker);
        }
        if catching_up {
            self.catch_up.get_or_insert_with(CatchUp::default);
        }
    }

    /// Takes in the losses of state that the driver recorded before the
    /// machine's first step: part of building it, as
    /// [`restore`](Self::restore).
    pub(crate) fn restore_losses(&mut self, losses: impl IntoIterator<Item = Loss>) {
        for (worker, start) in losses {
            if self.losses.get(&worker).is_none_or(|&s| s < start) {
                if let Some(before) = self.losses.insert(worker, start) {
                    self.losses_tree.remove(&(worker, before));
                }
                self.losses_tree.insert((worker, start));
            }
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
        self.unheard
            .extend(unheard.into_iter().map(|w| (w, Gates::Every)));
        self.declares = declares;
    }

    /// Whether this worker still waits for an answer of `worker`.
    #[cfg(test)]
    pub(super) fn asks(&self, worker: WorkerId) -> bool {
        self.catch_up
            .as_ref()
            .and_then(|c| c.pending.as_ref())
            .is_some_and(|p| p.contains(&worker))
    }

    /// Whether it holds a whole answer of `worker`, which may wait for a
    /// list: it asks `worker` for its pins no more.
    #[cfg(test)]
    pub(super) fn answered(&self, worker: WorkerId) -> bool {
        self.answers.get(&worker).is_some_and(|a| a.whole)
    }

    /// The lists it waits for `worker` to name.
    #[cfg(test)]
    pub(super) fn wants(&self, worker: WorkerId) -> BTreeSet<List> {
        let of = self.wanted.iter().filter(|(_, w)| w.from == worker);
        of.map(|((list, _), _)| *list).collect()
    }

    /// Whether [`forget_catch_up`](Self::forget_catch_up) changes anything.
    #[cfg(test)]
    pub(super) fn keeps_catch_up(&self) -> bool {
        let none = self.named.is_empty() && self.asked.is_empty() && self.heard.is_empty();
        let none = none && self.losses.is_empty() && self.answers.is_empty();
        let none = none && self.taken.is_empty() && self.wanted.is_empty();
        let none = none && self.waiting.is_empty();
        self.catch_up.is_none() && !none
    }

    /// Forgets what this worker learned as it caught up, which nothing here
    /// reads once the driver stored it: worlds that differ only in it are
    /// one to a search.
    #[cfg(test)]
    pub(super) fn forget_catch_up(&mut self) {
        if self.catch_up.is_none() {
            self.named.clear();
            self.asked.clear();
            self.asked_tree = tree_of([self.me]);
            self.heard.clear();
            self.losses.clear();
            self.losses_tree = loss_tree_of([]);
            self.answers.clear();
            self.taken.clear();
            self.wanted.clear();
            self.waiting.clear();
        }
    }

    /// Asks `workers`, of those not heard since the loss, for their pins,
    /// once this worker caught up.
    fn ask_unheard(&self, workers: &BTreeSet<WorkerId>, out: &mut Vec<Output>) {
        if self.catch_up.is_none() && self.declares {
            let unheard = workers.iter().filter(|w| self.unheard.contains_key(w));
            self.ask_each(unheard, out);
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
        let dropped: Vec<WorkerId> = (self.answers.iter())
            .filter(|(_, a)| !a.lost)
            .map(|(&w, _)| w)
            .collect();
        for worker in dropped {
            self.drop_answer(worker);
        }
        if let Some(c) = self.catch_up.as_mut()
            && let Some(pending) = c.pending.as_mut()
        {
            for &worker in &self.asked {
                if pending.insert(worker) {
                    c.again.insert(worker);
                    self.awaited_grew.0.push(worker);
                }
            }
        }
        self.ask_each(self.asked.iter(), out);
    }

    /// Whether this worker waits for an answer of `worker`.
    fn waits_for(&self, worker: WorkerId) -> bool {
        match &self.catch_up {
            None => self.unheard.contains_key(&worker),
            Some(c) if c.learned => false,
            Some(c) => c.pending.as_ref().is_some_and(|p| p.contains(&worker)),
        }
    }

    /// Whom this worker knows, for an answer to `asker`; `losses` is the
    /// digest of the losses recorded.
    pub(crate) fn digests(&self, asker: WorkerId, losses: Digest) -> Digests {
        Digests {
            universe: self.universe_tree.digest(),
            view: self.view_with(asker).digest(),
            losses,
        }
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
            // Of a worker heard again for some holds, it takes theirs.
            let mut pins = answer.pins;
            pins.retain(|(of, _), _| self.takes_from(from, of));
            out.push(Output::Told { from, pins });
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
        self.heard.insert(from, answer.start);
        if c.again.remove(&from) {
            for named in c.listed.values_mut() {
                named.retain(|(w, _)| *w != from);
            }
        }
        for ((of, key), set) in answer.pins {
            if let Object::Register(name) = of {
                let named = c.listed.entry((name, key)).or_default();
                named.extend(set.each().map(|set| (from, set)));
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
        named.extend(set.each().map(|set| (from, set)));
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
            let unheard = others.filter(|w| !self.heard.contains_key(w));
            self.unheard = unheard.map(|w| (w, Gates::Every)).collect();
        }
        let Some(c) = self.catch_up.as_ref() else {
            return;
        };
        let sets = c
            .listed
            .iter()
            .filter_map(|(k, named)| {
                let held = named.iter().any(|(_, p)| p.holds(self.me));
                let lost = self.lost && (held || !self.unheard().is_empty());
                Some((k.clone(), Learned::new(self.set_of(named)?, named, lost)))
            })
            .collect();
        out.push(Output::Learned(sets));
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
        let from = out.len();
        match input {
            Input::View(members) => {
                let now: BTreeSet<WorkerId> = members.iter().copied().collect();
                let entered = &now - &self.view;
                self.set_view(now);
                self.newcomers.retain(|w| !self.view.contains(w));
                self.step(Input::Seen(members.clone()), out);
                self.ask_also(&members, out);
                self.ask_unheard(&entered, out);
                self.learned(out);
                // After the catch-up let go of those that left for good.
                self.ask_unsent(out);
                self.push(out);
            }
            Input::Unsent(worker) => self.unsent(worker, out),
            Input::Freed => self.ask_unsent(out),
            Input::Linked(worker) | Input::News(worker) => self.linked(worker, out),
            Input::Closed(worker) => self.closed(worker, out),
            Input::Incomplete { asker, start, lost } => {
                self.pushes.insert(asker, (start, lost));
                self.push(out);
            }
            Input::Hear(object) => self.hear(&object, out),
            Input::Took(worker) => {
                if self.unheard.remove(&worker).is_some() {
                    out.push(Output::Unheard(self.unheard()));
                }
            }
            Input::Asked(worker) => {
                self.owing.insert(worker);
                if !self.view.contains(&worker) {
                    self.newcomers.insert(worker);
                }
                self.step(Input::Seen(vec![worker]), out);
            }
            Input::Answered {
                asker,
                view,
                fresh,
                whole,
            } => {
                if whole {
                    self.owing.remove(&asker);
                    self.pushes.remove(&asker);
                }
                let now = self.view_with(asker);
                let kept = self.answered_by.entry(asker).or_default();
                if fresh {
                    kept.clear();
                }
                if now.digest() == view && kept.iter().all(|k| k.digest() != view) {
                    kept.push(now);
                }
            }
            Input::Gone(worker) => {
                self.answered_by.remove(&worker);
                self.newcomers.remove(&worker);
                self.drop_answer(worker);
                self.pushes.remove(&worker);
                self.owing.remove(&worker);
                self.lists_gone(worker);
                if self.declares
                    && let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned)
                    && self.asked.contains(&worker)
                    && let Some(pending) = c.pending.as_mut()
                    && pending.insert(worker)
                {
                    c.again.insert(worker);
                    self.awaited_grew.0.push(worker);
                }
                if let Some(c) = self.catch_up.as_mut()
                    && c.pending.as_ref().is_some_and(|p| p.contains(&worker))
                {
                    c.cannot.insert(worker);
                }
                // Asked again at once, as a relay may carry the question
                // while the member stays in the view; if no way takes it,
                // once a link to it opens, the view or reach changes, or news
                // of it comes.
                if self.waits_for(worker) && self.view.contains(&worker) {
                    self.ask_again([worker].into(), out);
                } else if self.waits_for(worker) {
                    self.unsent.insert(worker);
                }
                self.ask_lists(out);
                self.learned(out);
                self.push(out);
            }
            // It answered every catch-up question it held, or its leave
            // would have said no goodbye, so the catch-up waits for it no
            // more. One that leaves the view with no goodbye is waited for,
            // as one that is down.
            Input::Left(worker) => {
                if let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned)
                    && let Some(pending) = c.pending.as_mut()
                    && pending.remove(&worker)
                {
                    c.again.remove(&worker);
                    c.cannot.remove(&worker);
                }
                self.unsent.remove(&worker);
                self.learned(out);
            }
            Input::Lost(worker, start) => {
                if let Some(before) = self.losses.insert(worker, start) {
                    self.losses_tree.remove(&(worker, before));
                }
                self.losses_tree.insert((worker, start));
                // A start before that one asks no more: the one that lost
                // its state asks on links of its own. The push kept for the
                // start that lost its state is still owed to it.
                if self.pushes.get(&worker).is_some_and(|&(s, _)| s < start) {
                    self.pushes.remove(&worker);
                }
                let answer = self.answers.get(&worker).map(|a| a.start);
                let heard = self.heard.get(&worker).copied().or(answer);
                if heard.is_some_and(|h| h < start)
                    && let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned)
                    && let Some(pending) = c.pending.as_mut()
                {
                    self.heard.remove(&worker);
                    if pending.insert(worker) {
                        c.again.insert(worker);
                        self.awaited_grew.0.push(worker);
                    }
                    self.drop_answer(worker);
                    self.lists_gone(worker);
                    self.ask_each([worker].iter(), out);
                    self.ask_lists(out);
                }
                // An answer whose losses are now this worker's counts.
                let waiting = self.own_grown();
                if !waiting.is_empty() {
                    self.recount(waiting, out);
                }
            }
            Input::Seen(workers) => {
                let new: Vec<WorkerId> = workers.into_iter().filter(|&w| self.see(w)).collect();
                if !new.is_empty() {
                    out.push(Output::Store(new));
                    if self.settled {
                        out.push(Output::Grown);
                    }
                    let waiting = self.own_grown();
                    if !waiting.is_empty() {
                        self.recount(waiting, out);
                    }
                }
            }
            Input::Complete => {
                self.complete = true;
                self.want_waiting(out);
                self.learned(out);
                self.settle(out);
                self.push(out);
            }
            Input::CatchUp {
                declares,
                members,
                lost,
            } => {
                if self.admitted_again(&members, lost, out) {
                    return;
                }
                let Some(c) = self.catch_up.as_mut().filter(|c| c.pending.is_none()) else {
                    return;
                };
                c.pending = Some(BTreeSet::new());
                self.declares = declares;
                self.lost = lost;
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
            listed @ Input::Listed { .. } => self.listed(listed, out),
            Input::Workers {
                id,
                from,
                universe,
                view,
                losses,
            } => {
                // A reply ends the ask it answers, also once the answer
                // that asked was let go, and the lists it brings count for
                // every answer whose digests they have.
                if id == self.listing {
                    self.take_lists(from, universe, view, losses, out);
                }
            }
            Input::Stored => {
                if self.catch_up.as_ref().is_some_and(|c| c.learned) {
                    self.catch_up = None;
                    self.answers.clear();
                    self.waiting.clear();
                    // Those not heard are asked again from the start: a push
                    // names what follows a place that is forgotten now.
                    self.ask_unheard(&self.view, out);
                    self.settle(out);
                    // Its answers no longer say that it lost its state.
                    self.pushes.values_mut().for_each(|(_, lost)| *lost = false);
                    self.push(out);
                }
            }
        }
        self.went(&out[from..]);
    }
}

#[cfg(test)]
mod tests;
