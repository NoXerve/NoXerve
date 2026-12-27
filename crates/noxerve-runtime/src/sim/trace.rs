//! The trace of a run's steps, for comparing two runs: every step while
//! they are few, and past [`KEPT`] the last ones, with a digest of all
//! those before. A run that goes on for good, as a test that waits for
//! what never comes, then holds a bounded trace and fails on its own check
//! or on its runner's timeout, and two runs still compare as wholes.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use super::Step;

/// How many steps a trace keeps.
const KEPT: usize = 1 << 22;

#[derive(Default)]
pub(super) struct Trace {
    kept: VecDeque<Step>,
    /// How many steps went, and the digest of them, in order.
    gone: Option<(u64, DefaultHasher)>,
}

impl Trace {
    pub(super) fn push(&mut self, step: Step) {
        if self.kept.len() == KEPT
            && let Some(first) = self.kept.pop_front()
        {
            let (count, digest) = self.gone.get_or_insert_with(|| (0, DefaultHasher::new()));
            *count += 1;
            first.hash(digest);
        }
        self.kept.push_back(step);
    }

    /// The steps kept, after a step that stands for those gone.
    pub(super) fn steps(&self) -> Vec<Step> {
        let gone = self
            .gone
            .as_ref()
            .map(|(count, digest)| Step::Gone(*count, digest.finish()));
        gone.into_iter().chain(self.kept.iter().cloned()).collect()
    }
}
