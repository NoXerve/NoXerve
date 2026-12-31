//! The steps of the `pins` state machine, each input and what it gives.

use super::*;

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
