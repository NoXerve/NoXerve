//! The questions an answerer keeps to push their answers, one for each
//! link of an asker.
//!
//! A worker whose answer was not complete keeps the question it answered,
//! after what that answer named, and answers it once more, unasked, as soon
//! as its answer can be complete ([`Output::Push`](super::Output::Push)).
//! Questions of one asker over two links may come in another order than
//! they went, so a question takes the place only of the one kept for its
//! own link, and a link that closes takes its question along. The runtime
//! keeps its questions here, and so does the model of a catch-up over one
//! link, so both follow the same rule.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Part, Place};

/// The questions kept, by asker and by the id of the link each came by,
/// each with the place it asks after.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct KeptQuestions<Q> {
    kept: BTreeMap<(WorkerId, u64), (Q, Option<Place>)>,
}

impl<Q> Default for KeptQuestions<Q> {
    fn default() -> Self {
        Self {
            kept: BTreeMap::new(),
        }
    }
}

impl<Q> KeptQuestions<Q> {
    /// Keeps `question` of `asker`, after `after`, that came by link
    /// `link`, in place of the one kept for that link.
    pub(crate) fn keep(&mut self, asker: WorkerId, link: u64, question: Q, after: Option<Place>) {
        self.kept.insert((asker, link), (question, after));
    }

    /// `part` answered `question` of `asker`, after `after`, that came by
    /// link `link`. One whose answer ends not complete, and that a push
    /// completes, is kept, after the last place the part named, or after
    /// the question's own place if it named nothing; of a worker that lost
    /// its state, from the start, as what it named counts for nothing. One
    /// whose answer ends otherwise is forgotten. A part that says `more`
    /// leaves the question kept for the link as it was, so a part that is
    /// late, or that went out after one made later, takes no push away.
    /// Returns whether it was kept.
    pub(crate) fn answered(
        &mut self,
        (asker, link): (WorkerId, u64),
        question: Q,
        after: Option<Place>,
        part: &Part,
    ) -> bool {
        if part.more() {
            return false;
        }
        if !part.incomplete() {
            self.kept.remove(&(asker, link));
            return false;
        }
        let next = (part.last_place().cloned())
            .or(after)
            .filter(|_| !part.is_lost());
        self.keep(asker, link, question, next);
        true
    }

    /// The questions of `asker`, each with its link and its place, to
    /// answer again; none is kept any more.
    pub(crate) fn take(&mut self, asker: WorkerId) -> Vec<(u64, Q, Option<Place>)> {
        let links: Vec<(WorkerId, u64)> = (self.kept.range((asker, 0)..=(asker, u64::MAX)))
            .map(|(key, _)| *key)
            .collect();
        (links.into_iter())
            .filter_map(|key| self.kept.remove(&key).map(|(q, after)| (key.1, q, after)))
            .collect()
    }

    /// Whether a question of `asker` is kept.
    pub(crate) fn keeps(&self, asker: WorkerId) -> bool {
        (self.kept.range((asker, 0)..=(asker, u64::MAX)))
            .next()
            .is_some()
    }

    /// The link with id `link` closed, and its question with it.
    pub(crate) fn closed(&mut self, link: u64) {
        self.kept.retain(|(_, l), _| *l != link);
    }
}
