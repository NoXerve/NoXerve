//! The answers of one phase of an operation that still stand.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::Reply;
use crate::Incarnation;

/// The recoveries an operation learned of, and the answers of its current
/// phase. An answer from an incarnation older than a recovery is void: the
/// state behind it may be lost.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Heard<T> {
    recovered: BTreeMap<WorkerId, Incarnation>,
    current: BTreeMap<WorkerId, (Incarnation, T)>,
}

impl<T> Default for Heard<T> {
    fn default() -> Self {
        Self {
            recovered: BTreeMap::new(),
            current: BTreeMap::new(),
        }
    }
}

impl<T> Heard<T> {
    /// Takes in the recoveries that `reply` names, and drops the answers
    /// they make void. Returns whether the reply itself stands.
    pub(super) fn learn(&mut self, from: WorkerId, reply: &Reply) -> bool {
        for &(w, incarnation) in &reply.recovered {
            let known = self.recovered.entry(w).or_default();
            *known = (*known).max(incarnation);
        }
        let recovered = &self.recovered;
        let stands =
            |w: &WorkerId, inc: Incarnation| recovered.get(w).is_none_or(|&since| inc >= since);
        self.current.retain(|w, (inc, _)| stands(w, *inc));
        stands(&from, reply.incarnation)
    }

    /// Keeps the answer of `from`.
    pub(super) fn keep(&mut self, from: WorkerId, incarnation: Incarnation, answer: T) {
        self.current.insert(from, (incarnation, answer));
    }

    /// Forgets the answers, for a new phase; not the recoveries.
    pub(super) fn clear(&mut self) {
        self.current.clear();
    }

    /// Whether the answer of `from` stands.
    pub(super) fn has(&self, from: WorkerId) -> bool {
        self.current.contains_key(&from)
    }

    /// Who gave the answers that stand, and in which incarnation.
    pub(super) fn by(&self) -> Vec<(WorkerId, Incarnation)> {
        self.current.iter().map(|(&w, (i, _))| (w, *i)).collect()
    }

    /// How many answers stand.
    pub(super) fn count(&self) -> usize {
        self.current.len()
    }

    /// The answers that stand.
    pub(super) fn answers(&self) -> impl Iterator<Item = &T> {
        self.current.values().map(|(_, answer)| answer)
    }
}
