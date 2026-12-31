//! Shares of the hold model's runs.
//!
//! A search too large for one runner's memory goes in shares
//! ([`HoldModel::share`]). Share `i` of `n` keeps every action of a state
//! where no fault was taken yet, or two or more were. Where exactly one
//! was, it keeps every action that spends no fault, and of those that
//! spend one, the faults of class `i`. The `j`th fault offered there, from
//! 0, has class `(r + s + e + j) mod n`, for round `r`, `s` messages
//! handled in it and `e` events of the run so far, so that the classes
//! take turns from step to step. A fault is any action that spends the
//! budget.
//!
//! The shares go by the second fault, not the first. A first fault taken
//! at the start, such as a postponement that changes little, has nearly
//! every run of three faults after it, and in the share of its own class
//! alone that would be more than half the search.
//!
//! Every run of the model lies in one share at least. A run with fewer
//! than two faults lies in every share, and any other in the share of its
//! second fault, as each of its steps is kept there. So every
//! counterexample does, and a search of every share covers what one
//! search of the whole would. A state reached only by runs of other
//! shares is not searched in this one, and is searched in theirs.
//!
//! A share finds nothing that the whole would not. It only takes faults
//! away from states where one was taken, and each such state offers a
//! step that spends none, as the next message's delivery, the next tick, a
//! round, `Calm` or the view's change. So no state of a share ends where
//! the whole goes on. Fairness asks only for rounds and calm, which no
//! share takes away, and the faults a share leaves out are of no fairness
//! class, so a cycle fair in a share is fair in the whole. A liveness
//! counterexample of a share is one of the whole.

use stateright::Model;

use super::{Action, HoldModel, World};

impl HoldModel {
    /// Keeps of `actions`, offered in `w`, those of this model's share
    /// (see the module). Where exactly one fault was taken it keeps each
    /// that spends no fault and the faults of the share's class, and
    /// elsewhere all of them.
    pub(super) fn keep_share(&self, w: &World, actions: &mut Vec<Action>) {
        let (index, count) = (usize::from(self.share.0), usize::from(self.share.1));
        if count <= 1 || self.faults - w.faults != 1 {
            return;
        }
        // The class of the next fault offered, from the round, the
        // messages handled in it, the events of the run and the faults
        // offered before it here.
        let mut class = (w.round as usize)
            .wrapping_add(usize::from(w.steps))
            .wrapping_add(usize::from(w.spent));
        actions.retain(|a| {
            let spends = (self.next_state(w, a.clone())).is_some_and(|n| n.faults < w.faults);
            if !spends {
                return true;
            }
            let kept = class % count == index;
            class = class.wrapping_add(1);
            kept
        });
    }
}
