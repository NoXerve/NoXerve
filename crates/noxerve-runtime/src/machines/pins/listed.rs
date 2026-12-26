//! An answer to a catch-up question ([`Input::Listed`]).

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
            self.answers.remove(&from);
            self.awaits_push.insert(from);
            return;
        }
        let answer = self.answers.entry(from).or_default();
        if answer.start < start {
            *answer = Answer {
                start,
                ..Answer::default()
            };
        }
        // Two answers to one question count once.
        if answer.whole || answer.after != after {
            return;
        }
        // One that is not complete is completed by a push, of what follows.
        match !more && !complete && !lost_too {
            true => self.awaits_push.insert(from),
            false => self.awaits_push.remove(&from),
        };
        if let Some((place, _)) = pins.last() {
            answer.after = Some(place.clone());
        }
        answer.pins.extend(pins);
        answer.lost = lost_too;
        answer.needs.insert((List::View, knows.view));
        if more && answer.after != after {
            self.ask_each([from].iter(), out);
        } else if !more && (complete || lost_too) {
            answer.needs.insert((List::Universe, knows.universe));
            answer.needs.insert((List::Losses, knows.losses));
            answer.whole = true;
            if lost_too && !self.all {
                self.ask_for_all(out);
            }
            self.count(out);
        }
    }
}
