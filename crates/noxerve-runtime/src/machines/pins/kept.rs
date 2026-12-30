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

/// The questions kept, by asker and by the id of the link each came by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct KeptQuestions<Q> {
    kept: BTreeMap<(WorkerId, u64), Q>,
}

impl<Q> Default for KeptQuestions<Q> {
    fn default() -> Self {
        Self {
            kept: BTreeMap::new(),
        }
    }
}

impl<Q> KeptQuestions<Q> {
    /// Keeps `question` of `asker` that came by link `link`, in place of
    /// the one kept for that link.
    pub(crate) fn keep(&mut self, asker: WorkerId, link: u64, question: Q) {
        self.kept.insert((asker, link), question);
    }

    /// The answer to the last question over link `link` was complete, so
    /// none is kept for that link.
    pub(crate) fn forget(&mut self, asker: WorkerId, link: u64) {
        self.kept.remove(&(asker, link));
    }

    /// The questions of `asker`, each with its link, to answer again; none
    /// is kept any more.
    pub(crate) fn take(&mut self, asker: WorkerId) -> Vec<(u64, Q)> {
        let links: Vec<(WorkerId, u64)> = (self.kept.range((asker, 0)..=(asker, u64::MAX)))
            .map(|(key, _)| *key)
            .collect();
        (links.into_iter())
            .filter_map(|key| self.kept.remove(&key).map(|q| (key.1, q)))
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
