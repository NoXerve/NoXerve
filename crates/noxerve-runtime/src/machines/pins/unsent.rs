//! Questions and answers on events.
//!
//! A question that no link took (no link to the worker was held, and no
//! relay passed it on, [`Input::Unsent`]), or whose worker's last link
//! closed ([`Input::Gone`]), stays asked and unanswered: the worker is
//! asked again once a link to it opens ([`Input::Linked`]) or the view
//! changes, as either may give a way to it. One whose link closed while
//! another is open is asked again over that one ([`Input::Closed`]), also
//! if it waits for a push: the kept question was the one that went over
//! the closed link. A
//! question that is late only delays the catch-up, which ends once each
//! worker asked has answered.
//!
//! An answer that is not complete is completed by a **push**, not asked
//! for again: the answerer keeps the asker's last question
//! ([`Input::Incomplete`]), and once its answer can be complete (its first
//! view is complete, no newcomer is awaited, and it caught up after a loss
//! if it said it lost its state) it answers it again, once
//! ([`Output::Push`]). A crash on
//! either side closes the link: the asker asks again as a link opens, and
//! the answerer, started again, kept nothing.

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

    /// A link to `worker` closed, and another is open: what went over the
    /// closed one may be lost, so it is asked again, unless its answer
    /// comes as a push.
    pub(super) fn closed(&mut self, worker: WorkerId, out: &mut Vec<Output>) {
        // A push waited for may have had only that link to go over: the
        // question again replaces the one the worker kept.
        if self.waits_for(worker) {
            self.ask_each([worker].iter(), out);
        }
    }

    /// Pushes the answers that can be complete now, each once.
    pub(super) fn push(&mut self, out: &mut Vec<Output>) {
        let ready: Vec<_> = (self.pushes.iter())
            .filter(|&(&asker, &lost)| !lost && self.answers_in_full(asker))
            .map(|(&asker, _)| asker)
            .collect();
        for asker in ready {
            self.pushes.remove(&asker);
            out.push(Output::Push(asker));
        }
    }
}
