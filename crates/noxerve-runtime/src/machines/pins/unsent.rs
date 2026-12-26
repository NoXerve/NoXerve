//! Questions that no link took: no link to the worker was held, and no
//! relay passed it on ([`Input::Unsent`]). The worker stays asked and
//! unanswered, and is asked again once a link to it opens
//! ([`Input::Linked`]) or the view changes, as either may give a way to it.
//! A question that is late only delays the catch-up, which ends once each
//! worker asked has answered.

use super::*;

impl Pins {
    /// The question to `worker` was not sent.
    pub(super) fn unsent(&mut self, worker: WorkerId) {
        if self.waits_for(worker) {
            self.unsent.insert(worker);
        }
    }

    /// A link to `worker` opened: it is asked again if its question was
    /// not sent.
    pub(super) fn linked(&mut self, worker: WorkerId, out: &mut Vec<Output>) {
        if self.unsent.remove(&worker) && self.waits_for(worker) {
            self.ask_each([worker].iter(), out);
        }
    }

    /// The view changed: each worker whose question was not sent is asked
    /// again.
    pub(super) fn ask_unsent(&mut self, out: &mut Vec<Output>) {
        let unsent = std::mem::take(&mut self.unsent);
        let again: Vec<_> = (unsent.into_iter())
            .filter(|&w| self.waits_for(w))
            .collect();
        self.ask_each(again.iter(), out);
    }
}
