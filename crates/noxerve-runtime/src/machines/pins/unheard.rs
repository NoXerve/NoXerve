//! The workers that a worker has not heard again, and the objects each
//! keeps from a first set (docs/protocol.md, unheard workers).
//!
//! A worker that lost its state may have held a pin of any object that
//! only another worker knows as well, so each worker it has not heard
//! since gates every object. A hold's voter that dropped its first pin
//! lost only what that hold's pins were, so each worker it has not heard
//! since gates that hold alone. One rule reads both. A worker that is not
//! heard for an object keeps that object from a first set its answer may
//! name another set beside.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{Object, Output, Pins};

/// What a worker that is not heard again gates.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Gates {
    /// Every object, as this worker lost its state since it heard the
    /// worker.
    Every,
    /// These holds, whose voters dropped their first pins since.
    Objects(BTreeSet<Object>),
}

impl Gates {
    /// Whether this gates `object`.
    fn gates(&self, object: &Object) -> bool {
        match self {
            Gates::Every => true,
            Gates::Objects(of) => of.contains(object),
        }
    }
}

impl Pins {
    /// Whether this worker has not heard one of `workers` again for
    /// `object`, since it lost its state or since the voter of hold
    /// `object` dropped its pin.
    pub(crate) fn has_unheard(
        &self,
        workers: impl IntoIterator<Item = WorkerId>,
        object: &Object,
    ) -> bool {
        let gates = |w: WorkerId| self.unheard.get(&w).is_some_and(|g| g.gates(object));
        workers.into_iter().any(gates)
    }

    /// The workers this one has not heard again for `object`.
    pub(crate) fn unheard_for<'a>(
        &'a self,
        object: &'a Object,
    ) -> impl Iterator<Item = WorkerId> + 'a {
        let gated = move |(w, g): (&WorkerId, &Gates)| g.gates(object).then_some(*w);
        self.unheard.iter().filter_map(gated)
    }

    /// The workers this one has not heard since it lost its state, sorted.
    /// Those gate every object, and are stored. Those a hold's voter hears
    /// again after its drop are not, as the voter's stored state brings them
    /// back at each start ([`Pins::restore_hearing`]).
    pub(crate) fn unheard(&self) -> Vec<WorkerId> {
        let lost = |(w, g): (&WorkerId, &Gates)| (*g == Gates::Every).then_some(*w);
        self.unheard.iter().filter_map(lost).collect()
    }

    /// Whether this worker, which holds no pin of `object`, may have held
    /// one to `set` before it lost its state or its voter dropped it, since
    /// those of `set` that it has not heard again for `object` make a
    /// quorum with it.
    pub(crate) fn withholds(&self, set: &[WorkerId], object: &Object) -> bool {
        let unheard = self.unheard_for(object).filter(|w| set.contains(w));
        unheard.count() >= (set.len() / 2).max(1)
    }

    /// Takes in that the voter of hold `object` dropped its first pin, in a
    /// run before, as part of building the machine, as the voter's stored
    /// state says (docs/protocol.md, voter set, rule 7).
    pub(crate) fn restore_hearing(&mut self, object: Object) {
        self.gate(&object);
    }

    /// Gates the holds whose voters dropped their pins on `worker`, which
    /// this worker sees for the first time, as it was never heard since.
    pub(super) fn gate_new(&mut self, worker: WorkerId) {
        if worker == self.me || self.hearing.is_empty() {
            return;
        }
        let gates = (self.unheard.entry(worker)).or_insert_with(|| Gates::Objects(BTreeSet::new()));
        if let Gates::Objects(of) = gates {
            of.extend(self.hearing.iter().cloned());
        }
    }

    /// The voter of hold `object` drops its first pin, so this worker hears
    /// every worker of its universe again for that hold, and asks those in
    /// its view now.
    pub(super) fn hear(&mut self, object: &Object, out: &mut Vec<Output>) {
        let new = self.gate(object);
        let new: BTreeSet<WorkerId> = new.intersection(&self.view).copied().collect();
        self.ask_unheard(&new, out);
    }

    /// Gates `object` on every other worker of the universe, and on each
    /// that the universe takes in later; returns those it gates now and did
    /// not before.
    fn gate(&mut self, object: &Object) -> BTreeSet<WorkerId> {
        self.hearing.insert(object.clone());
        let mut new = BTreeSet::new();
        for &w in self.universe.iter().filter(|&&w| w != self.me) {
            let gates = (self.unheard.entry(w)).or_insert_with(|| Gates::Objects(BTreeSet::new()));
            if let Gates::Objects(of) = gates
                && of.insert(object.clone())
            {
                new.insert(w);
            }
        }
        new
    }

    /// Whether this worker takes the pin of `object` that `worker` names
    /// as it is heard again, one of an object it gates, or any from a
    /// worker it does not wait for.
    pub(super) fn takes_from(&self, worker: WorkerId, object: &Object) -> bool {
        self.unheard.get(&worker).is_none_or(|g| g.gates(object))
    }
}
