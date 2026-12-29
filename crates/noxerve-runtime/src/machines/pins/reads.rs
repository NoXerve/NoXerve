//! What the machine knows, read without a step: its view and whether it
//! is complete, the workers it has not heard, owes or awaits, the sets it
//! was named, and its universe.

use std::collections::BTreeSet;

use super::{NamedSet, Pins};

/// What a worker owes askers ([`Pins::owed`]).
#[derive(Debug, Default)]
pub(crate) struct Owed {
    /// Those whose answer is under way: read, or in parts, and not posted
    /// whole yet.
    pub(crate) reading: Vec<WorkerId>,
    /// Those whose answer was not complete, and waits for its first view to
    /// complete or a newcomer to enter its view.
    pub(crate) waits: Vec<WorkerId>,
    /// Those it answered that it lost its state, which wait for its
    /// catch-up.
    pub(crate) lost: Vec<WorkerId>,
}
use noxerve_placement::WorkerId;

impl Pins {
    /// Whether `worker` is in the view.
    #[cfg(test)]
    pub(in crate::machines) fn sees(&self, worker: WorkerId) -> bool {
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

    /// Whether an answer to `asker` is complete: this worker's first view
    /// is complete, and it awaits no newcomer. A worker started again knows
    /// no newcomer of the start before, and before its first view is
    /// complete it does not know whom the group holds: an answer then would
    /// leave out a worker that settled meanwhile.
    pub(crate) fn answers_in_full(&self, asker: WorkerId) -> bool {
        self.complete && !self.awaits_newcomer(asker)
    }

    /// Whether this worker started without state and has not caught up.
    pub(crate) fn is_catching_up(&self) -> bool {
        self.catch_up.is_some()
    }

    /// Whether this worker's first view is complete.
    pub(crate) fn is_view_complete(&self) -> bool {
        self.complete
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

    /// Whether this worker has not heard one of `workers` since it lost its
    /// state, or since a voter of its own dropped its pin.
    pub(crate) fn has_unheard(&self, workers: impl IntoIterator<Item = WorkerId>) -> bool {
        workers.into_iter().any(|w| self.unheard.contains(&w))
    }

    /// The workers this one has not heard since it lost its state, sorted.
    pub(crate) fn unheard(&self) -> Vec<WorkerId> {
        self.unheard.iter().copied().collect()
    }

    /// The askers this worker still owes a whole answer: a question came
    /// from each, and its whole answer is not posted, nor its last link
    /// closed. A leave says goodbye only once it owes none.
    pub(crate) fn owed(&self) -> Owed {
        let pushed = |lost: bool| -> Vec<WorkerId> {
            (self.pushes.iter())
                .filter(|(_, (_, l))| *l == lost)
                .map(|(&w, _)| w)
                .collect()
        };
        let reading = (self.owing.iter())
            .filter(|w| !self.pushes.contains_key(w))
            .copied()
            .collect();
        Owed {
            reading,
            waits: pushed(false),
            lost: pushed(true),
        }
    }

    /// The workers whose answers a worker that catches up still waits for,
    /// sorted: empty once it has them all.
    pub(crate) fn awaited(&self) -> Vec<WorkerId> {
        let pending = self.catch_up.as_ref().and_then(|c| c.pending.as_ref());
        pending.into_iter().flatten().copied().collect()
    }

    /// The workers the catch-up began to wait for after it had begun
    /// `before` times, in that order, and how many times it began in all.
    pub(crate) fn awaited_since(&self, before: usize) -> (usize, &[WorkerId]) {
        let grew = &self.awaited_grew.0;
        (grew.len(), &grew[before.min(grew.len())..])
    }

    /// The workers this worker's catch-up waits for that cannot answer it
    /// now: their last answer was not complete, or said they lost their
    /// state, so they wait for others themselves; or their last link
    /// closed.
    pub(crate) fn cannot_answer(&self) -> Vec<WorkerId> {
        let waiting = self.catch_up.as_ref().map(|c| &c.cannot);
        let waits = |w: &&WorkerId| waiting.is_some_and(|c| c.contains(*w));
        self.awaited().iter().filter(waits).copied().collect()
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

    /// How many workers are in the universe. It only grows, so this says
    /// which one it is.
    pub(crate) fn seen(&self) -> usize {
        self.universe.len()
    }

    /// The workers the universe grew by since it held `seen` of them, in
    /// the order it did.
    pub(crate) fn seen_since(&self, seen: usize) -> &[WorkerId] {
        let grew = &self.grew.0;
        &grew[seen.min(grew.len())..]
    }
}
