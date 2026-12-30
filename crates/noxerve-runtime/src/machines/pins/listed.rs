//! An answer to a catch-up question ([`Input::Listed`]).
//!
//! The worker that answers goes on from the last answer it gave, which may
//! answer another copy of a question, asked again on an event while the
//! first was on its way, by another view. So the last answer to a place
//! counts: it takes the place of what came after that place.

use super::*;

impl Pins {
    /// Takes in an answer of a worker asked for its pins.
    pub(super) fn listed(&mut self, input: Input, out: &mut Vec<Output>) {
        let Input::Listed {
            id,
            from,
            start,
            after,
            pins,
            more,
            knows,
            complete,
            lost,
        } = input
        else {
            return;
        };
        let past = self.losses.get(&from).is_some_and(|s| start < *s);
        if id != self.listing || !self.waits_for(from) || past {
            return;
        }
        let lost_too = lost && self.lost && self.catch_up.is_some();
        if let Some(c) = self.catch_up.as_mut() {
            let waits = (lost && !lost_too) || (!more && !complete && !lost_too);
            if waits {
                c.cannot.insert(from)
            } else {
                c.cannot.remove(&from)
            };
        }
        if lost && !lost_too {
            // It pushes its answer, from the start, once it caught up.
            self.drop_answer(from);
            return;
        }
        if self.answers.get(&from).is_some_and(|a| a.start < start) {
            self.drop_answer(from);
        }
        let answer = self.answers.entry(from).or_default();
        if answer.start < start {
            *answer = Answer {
                start,
                ..Answer::default()
            };
        }
        // The worker goes on from the last answer it gave, a push too, and
        // that may answer another copy of a question, one that events asked
        // again while the first was on its way, with other pins, as its view
        // changed between. So the last answer to a place counts: one that
        // follows a place this worker has the answer up to takes the place
        // of what came after that place. One that follows a place past the
        // last it has would leave a gap.
        if answer.whole || after > answer.after {
            return;
        }
        // The same part again asks nothing: the part after it was asked.
        let again = answer.more && answer.after.as_ref() == pins.last().map(|(p, _)| p);
        if after.is_none() {
            // The views of the answer before are the worker's no more.
            answer.needs.clear();
        }
        answer
            .pins
            .retain(|place, _| after.as_ref().is_some_and(|a| place <= a));
        answer.after.clone_from(&after);
        // One that is not complete is completed by a push, of what follows:
        // nothing asks that worker again.
        if let Some((place, _)) = pins.last() {
            answer.after = Some(place.clone());
        }
        answer.pins.extend(pins);
        answer.more = more;
        answer.lost = lost_too;
        answer.needs.insert((List::View, knows.view));
        if more && !again {
            self.ask_each([from].iter(), out);
        } else if !more && (complete || lost_too) {
            answer.needs.insert((List::Universe, knows.universe));
            answer.needs.insert((List::Losses, knows.losses));
            answer.whole = true;
            if lost_too && !self.all {
                self.ask_for_all(out);
            }
            self.recount([from], out);
        }
    }
}
