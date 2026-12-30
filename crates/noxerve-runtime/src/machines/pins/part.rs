//! A part of an answer to a catch-up question, which pins it names, and
//! where it ends (docs/protocol.md, section 9.5, parts).
//!
//! The driver reads the pins after the question's place in order, and
//! offers each to the part. The part holds the whole rule of what an answer
//! names. A pin of a worker that cannot tell its set is always named, an
//! empty set never, and any other is left out where enough of the workers
//! in the answer's view name it ([`leaves_out`]). A part holds about its
//! budget of bytes, and at least one pin, and says `more` once a pin has no
//! room. The driver turns what it names into frames, and
//! [`KeptQuestions::answered`](super::KeptQuestions::answered) keeps the
//! question a push answers again.

use noxerve_placement::WorkerId;
use noxerve_replication::tree::Tree;

use super::{PinnedSet, Place, leaves_out};

/// A part of a list of pins.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pins: Vec<(Place, PinnedSet)>,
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
    /// view or a newcomer, or lost its state.
    cannot: bool,
    /// The worker lost its state, so what it names counts for nothing.
    lost: bool,
}

impl Part {
    /// A part of the answer of `me` to `asker`, which asked for `all` pins
    /// or for those that the workers of `view` do not name, of about
    /// `budget` bytes.
    pub(crate) fn new(
        me: WorkerId,
        asker: WorkerId,
        all: bool,
        view: &Tree<WorkerId>,
        budget: usize,
    ) -> Self {
        let named_by = (!all).then(|| {
            let mut others = view.clone();
            others.remove(&asker);
            others
        });
        Self {
            pins: Vec::new(),
            bytes: 0,
            budget,
            more: false,
            me,
            named_by,
            cannot: false,
            lost: false,
        }
    }

    /// The part of a worker that names nothing, as it cannot read what it
    /// answers with.
    pub(crate) fn empty(me: WorkerId) -> Self {
        Self {
            cannot: true,
            ..Self::new(me, me, true, &super::tree_of([]), 0)
        }
    }

    /// The part of a worker that lost its state, which names nothing that
    /// counts.
    pub(crate) fn lost(me: WorkerId) -> Self {
        Self {
            lost: true,
            ..Self::empty(me)
        }
    }

    /// Offers the pin at `place` to `set`, of about `bytes`. Returns whether
    /// the part had room for it, named or left out; one that had none says
    /// `more`, and the driver offers no more. A pin that is larger than a
    /// part has a part of its own.
    pub(crate) fn offer(&mut self, place: Place, set: PinnedSet, bytes: usize) -> bool {
        if set.set.is_empty() || (!set.unsure && self.leaves_out(&set.set, &set.sealed)) {
            return true;
        }
        self.more |= self.bytes > 0 && self.bytes + bytes > self.budget;
        if self.more {
            return false;
        }
        self.bytes += bytes;
        self.pins.push((place, set));
        true
    }

    /// Whether enough others name the pin to `set`, which seals `sealed`.
    fn leaves_out(&self, set: &[WorkerId], sealed: &[WorkerId]) -> bool {
        let named = |w: WorkerId| self.named_by.as_ref().is_some_and(|t| t.contains(&w));
        leaves_out(self.me, set, sealed, named)
    }

    /// The answer cannot be complete if the worker `waits` for its first
    /// view or a newcomer.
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
        !self.more && self.cannot
    }

    /// Whether the answer ends with this part, complete.
    pub(crate) fn whole(&self) -> bool {
        !self.more && !self.cannot
    }
}
