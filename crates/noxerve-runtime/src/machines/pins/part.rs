//! A part of an answer to a catch-up question, which pins it names, and
//! where it ends (docs/protocol.md, section 9.5, parts).
//!
//! The driver reads the pins after the question's place in order, and
//! offers each to the part. The part holds the whole rule of what an answer
//! names. It names only what follows the question's place, in order. A pin
//! of a worker that cannot tell its set is always named, an empty set
//! never, and any other is left out where enough of the workers in the
//! answer's view name it ([`leaves_out`]). A part holds about its budget of
//! bytes, and at least one pin, and says `more` once a pin has no room. It
//! says as well whether a push completes the answer. The driver turns what
//! it names into frames, and
//! [`KeptQuestions::answered`](super::KeptQuestions::answered) keeps the
//! question a push answers again.

use noxerve_placement::WorkerId;
use noxerve_replication::tree::Tree;

use super::{PinnedSet, Place, leaves_out};

/// A part of a list of pins.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pins: Vec<(Place, PinnedSet)>,
    /// The question's place. A pin at or before it is not named.
    after: Option<Place>,
    /// The place of the last pin offered after the question's, named or
    /// not.
    at: Option<Place>,
    /// A pin was offered at or before the place of one offered before it.
    misordered: bool,
    /// About what they take in a frame, and what a part may take.
    bytes: usize,
    budget: usize,
    /// There are more, which this part has no room for.
    more: bool,
    /// The worker that answers.
    me: WorkerId,
    /// The workers that name their pins to the asker as well; `None` if
    /// none is relied on.
    named_by: Option<Tree<WorkerId>>,
    /// The answer cannot be complete, as the worker waits for its first
    /// view, a newcomer or its store, lost its state, or cannot read what
    /// it answers with.
    cannot: bool,
    /// A push completes an answer that cannot be complete now.
    pushed: bool,
    /// The worker lost its state, so what it names counts for nothing.
    lost: bool,
}

impl Part {
    /// A part of the answer of `me` to `asker`, which asked for what follows
    /// `after`, all pins or those that the workers of `view` do not name,
    /// of about `budget` bytes.
    pub(crate) fn new(
        me: WorkerId,
        asker: WorkerId,
        all: bool,
        view: &Tree<WorkerId>,
        after: Option<Place>,
        budget: usize,
    ) -> Self {
        let named_by = (!all).then(|| {
            let mut others = view.clone();
            others.remove(&asker);
            others
        });
        Self {
            pins: Vec::new(),
            after,
            at: None,
            misordered: false,
            bytes: 0,
            budget,
            more: false,
            me,
            named_by,
            cannot: false,
            pushed: true,
            lost: false,
        }
    }

    /// The part of a worker that names nothing.
    fn nothing(me: WorkerId) -> Self {
        Self {
            cannot: true,
            ..Self::new(me, me, true, &super::tree_of([]), None, 0)
        }
    }

    /// The part of a worker that cannot read or store what it answers
    /// with. It names nothing, and no push follows.
    pub(crate) fn unread(me: WorkerId) -> Self {
        Self {
            pushed: false,
            ..Self::nothing(me)
        }
    }

    /// The part of a worker that waits for the workers it knows to be
    /// stored. It names nothing, and a push follows, after the question's
    /// place.
    pub(crate) fn unstored(me: WorkerId) -> Self {
        Self {
            pushed: true,
            ..Self::nothing(me)
        }
    }

    /// The part of a worker that lost its state, which names nothing that
    /// counts. A push follows, from the start.
    pub(crate) fn lost(me: WorkerId) -> Self {
        Self {
            lost: true,
            ..Self::nothing(me)
        }
    }

    /// Offers the pin at `place` to `set`, of about `bytes`. Returns whether
    /// the part had room for it, named or left out; one that had none says
    /// `more`, and the driver offers no more. A pin that is larger than a
    /// part has a part of its own. A place at or before the question's is
    /// not named. One at or before a place offered already is a fault of the
    /// driver, which reads the pins in order. It is not skipped, as an
    /// answer would then cover its range without it, and the driver says
    /// the part is no answer ([`Part::misordered`]).
    pub(crate) fn offer(&mut self, place: Place, set: PinnedSet, bytes: usize) -> bool {
        if self.after.as_ref().is_some_and(|after| place <= *after) {
            return true;
        }
        let misordered = self.at.as_ref().is_some_and(|at| place <= *at);
        self.misordered |= misordered;
        debug_assert!(!misordered, "a pin offered out of order, at {place:?}");
        if set.set.is_empty() || (!set.unsure && self.leaves_out(&set.set, &set.sealed)) {
            self.at = Some(place);
            return true;
        }
        self.more |= self.bytes > 0 && self.bytes + bytes > self.budget;
        if self.more {
            return false;
        }
        self.bytes += bytes;
        self.at = Some(place.clone());
        self.pins.push((place, set));
        true
    }

    /// Whether enough others name the pin to `set`, which seals `sealed`.
    fn leaves_out(&self, set: &[WorkerId], sealed: &[WorkerId]) -> bool {
        let named = |w: WorkerId| self.named_by.as_ref().is_some_and(|t| t.contains(&w));
        leaves_out(self.me, set, sealed, named)
    }

    /// The answer cannot be complete if the worker `waits` for its first
    /// view or a newcomer. A push completes it.
    pub(crate) fn waits(&mut self, waits: bool) {
        self.cannot |= waits;
    }

    /// The pins named, in order.
    pub(crate) fn into_pins(self) -> Vec<(Place, PinnedSet)> {
        self.pins
    }

    /// The place of the last pin named.
    pub(crate) fn last_place(&self) -> Option<&Place> {
        self.pins.last().map(|(place, _)| place)
    }

    /// Whether a pin was offered out of order. The part is then no answer.
    pub(crate) fn misordered(&self) -> bool {
        self.misordered
    }

    /// Whether there are more pins than this part has room for.
    pub(crate) fn more(&self) -> bool {
        self.more
    }

    /// Whether the worker lost its state.
    pub(crate) fn is_lost(&self) -> bool {
        self.lost
    }

    /// Whether the answer ends with this part, and is not complete. A push
    /// completes it.
    pub(crate) fn incomplete(&self) -> bool {
        !self.more && self.cannot && self.pushed
    }

    /// Whether the answer ends with this part, complete.
    pub(crate) fn whole(&self) -> bool {
        !self.more && !self.cannot
    }
}

#[cfg(test)]
mod tests {
    use super::super::tree_of;
    use super::*;
    use crate::machines::pins::Object;

    fn at(k: u8) -> Place {
        (Object::Register("r".into()), vec![k])
    }

    /// Worker 2 answers worker 1, and workers 3 and 4, in its view, are a
    /// set it is not in. A pin to that set is left out, as they name it,
    /// unless worker 2 cannot tell whether it is pinned to it. A pin to no
    /// set is never named.
    #[test]
    fn an_unsure_pin_is_named_where_others_name_its_set() {
        let view = tree_of([1, 2, 3, 4]);
        let mut part = Part::new(2, 1, false, &view, None, 1_000);
        let sure = PinnedSet::first(vec![3, 4]);
        let unsure = PinnedSet::told(vec![3, 4], Some(vec![vec![2, 3]]));
        assert!(part.offer(at(0), sure, 1));
        assert!(part.offer(at(1), unsure.clone(), 1));
        assert!(part.offer(at(2), PinnedSet::told(Vec::new(), None), 1));
        let named: Vec<_> = part.into_pins();
        assert_eq!(named, [(at(1), unsure)]);
    }

    /// A part names only what follows the question's place. A pin offered
    /// out of order is a fault of the driver, which a build with debug
    /// assertions stops at, and the part says so. It is not dropped.
    #[test]
    fn a_part_names_only_what_follows_its_place() {
        let view = tree_of([1, 2]);
        let mut part = Part::new(2, 1, true, &view, Some(at(1)), 1_000);
        let set = PinnedSet::first(vec![2]);
        for k in [0, 1, 3] {
            assert!(part.offer(at(k), set.clone(), 1));
        }
        assert!(!part.misordered());
        let late = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            part.offer(at(2), set.clone(), 1)
        }));
        assert_eq!(late.is_err(), cfg!(debug_assertions), "{late:?}");
        assert!(part.misordered());
        if cfg!(debug_assertions) {
            return;
        }
        assert!(part.offer(at(4), set.clone(), 1));
        let places: Vec<_> = part.into_pins().into_iter().map(|(p, _)| p).collect();
        assert_eq!(places, [at(3), at(2), at(4)]);
    }
}
