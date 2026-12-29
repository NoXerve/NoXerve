//! Questions and answers on events.
//!
//! Nothing is asked again on a timer: links carry each frame or close, so
//! each question that may be lost has an event that asks it again.
//!
//! A question whose worker's last link closed ([`Input::Gone`]) is asked
//! again at once while the worker stays in the view, over any way a frame
//! takes, a relay too. A question that no link took (no link to the worker
//! was held, and no relay passed it on, [`Input::Unsent`]), or whose
//! worker's last link closed while it is out of the view, stays asked and
//! unanswered: the worker is asked again once a link to it opens
//! ([`Input::Linked`]), membership brings news of it ([`Input::News`]) or
//! the view or the reach changes, as each may give a way to it, or once a
//! relay that had no place for it has one ([`Input::Freed`]). Each of
//! these asks once: a question that no link took again waits for the
//! next. One that comes while a question to the worker is on its way, and
//! might have given it a way, is kept for its outcome. If no link took that
//! question, it is asked again at once, as the event came before the
//! question was known to be unsent. So is a question for lists of
//! workers ([`Output::AskWorkers`]). One whose link closed while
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
//! the answerer, started again, kept nothing. A worker that cannot read or
//! store what it answers with answers that its answer is not complete,
//! and pushes nothing: its next start, whose links are new, is asked again.

use super::*;

impl Pins {
    /// The questions in `out` went, and their outcome is not known yet.
    pub(super) fn went(&mut self, out: &[Output]) {
        for o in out {
            if let Output::Ask { to, .. } | Output::AskWorkers { to, .. } = o {
                self.sending.insert(*to, false);
            }
        }
    }

    /// The question to `worker`, or the question for lists, was not sent.
    /// If an event that asks it again came while it was on its way, it is
    /// asked again now.
    pub(super) fn unsent(&mut self, worker: WorkerId, out: &mut Vec<Output>) {
        if self.sending.remove(&worker) == Some(true) {
            self.ask_again([worker].into(), out);
        } else if self.waits_for(worker) || self.fetches_from(worker) {
            self.unsent.insert(worker);
        }
    }

    /// A link to `worker` opened, or news of it came: it is asked again if
    /// its question was not sent.
    pub(super) fn linked(&mut self, worker: WorkerId, out: &mut Vec<Output>) {
        if let Some(woken) = self.sending.get_mut(&worker) {
            *woken = true;
        }
        if self.unsent.remove(&worker) {
            self.ask_again([worker].into(), out);
        }
    }

    /// The view changed, or a relay that had no place for a stream of this
    /// worker has one: each worker whose question was not sent is asked
    /// again.
    pub(super) fn ask_unsent(&mut self, out: &mut Vec<Output>) {
        self.sending.values_mut().for_each(|woken| *woken = true);
        let unsent = std::mem::take(&mut self.unsent);
        self.ask_again(unsent, out);
    }

    /// A link to `worker` closed, and another is open: what went over the
    /// closed one may be lost, so it is asked again. That is so also of a
    /// question whose answer comes as a push: the push would have gone over
    /// the closed link, and the question again replaces the one kept.
    pub(super) fn closed(&mut self, worker: WorkerId, out: &mut Vec<Output>) {
        self.ask_again([worker].into(), out);
    }

    /// Asks `workers` again for their pins if it waits for them, and for
    /// the lists it wanted of them.
    pub(super) fn ask_again(&mut self, workers: BTreeSet<WorkerId>, out: &mut Vec<Output>) {
        let waited = workers.iter().filter(|&&w| self.waits_for(w));
        self.ask_each(waited, out);
        if self.lists_again(&workers) {
            self.ask_lists(out);
        }
    }

    /// Pushes the answers that can be complete now, each once.
    pub(super) fn push(&mut self, out: &mut Vec<Output>) {
        let ready: Vec<_> = (self.pushes.iter())
            .filter(|&(&asker, &(_, lost))| !lost && self.answers_in_full(asker))
            .map(|(&asker, _)| asker)
            .collect();
        for asker in ready {
            self.pushes.remove(&asker);
            out.push(Output::Push(asker));
        }
    }
}
