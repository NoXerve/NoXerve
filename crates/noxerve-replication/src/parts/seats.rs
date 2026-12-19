//! Which workers decide for a part, so that no worker sits in many more
//! parts than another.
//!
//! A worker has a **seat** in each part that it decides for. Seats go to
//! **candidates**: the live workers that keep state, as the caller sees
//! them. With `n` candidates, `p` parts and `k` deciders each, none needs
//! more than `⌈k · p / n⌉` seats ([`bound`]): below twice the mean as long
//! as there are fewer than `2 · k · p` candidates. The bound of a worker
//! that is no candidate is zero.
//!
//! Workers may differ about who is a candidate, and about how many there
//! are. That decides nothing: who holds a seat is agreed in the part, and
//! the candidates only say whom to ask. Three rules need no common view:
//!
//! - a worker refuses a seat above its own bound ([`Seats::takes`]), and
//!   counts the seats it agreed to before they are installed;
//! - for balance, and when it stops being a candidate, a worker gives away
//!   its own seats only, and only to one that takes them ([`Seats::gives`]);
//! - it is free to stop once it holds no seat and can be given none
//!   ([`Seats::is_vacated`]), whatever anybody takes it for.
//!
//! **Law (it comes to rest).** While no view changes, also if the views
//! differ, each move of [`Seats::gives`] makes fewer the seats of those that
//! are no candidates in their own eyes, or leaves these and takes a seat
//! from a worker above its own bound to one below its own. Both fall
//! finitely often, whatever the part maps say. If the views are the same,
//! nobody is above the bound then: one with room is missing from some part
//! of any worker that has more seats.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use noxerve_placement::WorkerId;

use super::{Deciders, Part};

/// How many deciders a part has once there are as many workers.
pub const DECIDERS: usize = 3;

/// The most seats a candidate needs, of `parts` parts among `candidates`.
pub fn bound(parts: NonZeroU32, candidates: usize) -> usize {
    let seats = DECIDERS * usize::try_from(parts.get()).unwrap_or(usize::MAX / DECIDERS);
    seats.div_ceil(candidates.max(1))
}

/// The workers as this one sees them, for one part.
#[derive(Clone, Copy, Debug)]
pub struct Around<'a> {
    /// The live workers that keep state and are not leaving, in the order
    /// placement ranks them for the part. This one is among them if it is
    /// one. Without the workers that refused a seat they had to take
    /// ([`Plan::must`]): those are no candidates in their own eyes.
    pub candidates: &'a [WorkerId],
    /// The workers that are dead or have left.
    pub gone: &'a BTreeSet<WorkerId>,
    /// Those that had no room for a seat in this part since the view or the
    /// part map last changed.
    pub refused: &'a BTreeSet<WorkerId>,
}

/// A move that this worker should make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The next deciders.
    pub to: Vec<WorkerId>,
    /// The seat has to be filled, also by a worker without room.
    pub must: bool,
}

/// One worker's seats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seats {
    me: WorkerId,
    parts: NonZeroU32,
    held: BTreeSet<Part>,
    /// Seats agreed to and not installed yet, with the number of the
    /// deciders they were asked for.
    agreed: BTreeMap<Part, u64>,
    leaving: bool,
}

impl Seats {
    /// Worker `me`, without a seat, in a group of `parts` parts.
    pub fn new(me: WorkerId, parts: NonZeroU32) -> Self {
        Self {
            me,
            parts,
            held: BTreeSet::new(),
            agreed: BTreeMap::new(),
            leaving: false,
        }
    }

    /// The worker leaves in good order: it takes no seat any more, and
    /// [`plan`](Self::plan) gives away those it has.
    pub fn leave(&mut self) {
        self.leaving = true;
    }

    /// Whether it has no seat, and no mover can give it one any more: then
    /// it may go. One that went with a seat agreed to could be named as the
    /// only next decider of a part, which nobody could install then.
    pub fn is_vacated(&self) -> bool {
        self.held.is_empty() && self.agreed.is_empty()
    }

    /// The seats it agreed to that were not settled. Their movers may be
    /// gone or slow. The worker closes them by completing the part's move
    /// ([`Move::complete`](super::Move::complete)): afterwards the part has
    /// another number, and the seat is the worker's or nobody can give it.
    /// It does so when it leaves or is no candidate any more, and when it
    /// refuses another seat because of them.
    pub fn agreed(&self) -> impl Iterator<Item = Part> {
        self.agreed.keys().copied()
    }

    /// The seats it has.
    pub fn count(&self) -> usize {
        self.held.len()
    }

    /// `deciders` are installed at a majority: takes in whether the worker
    /// has the seat.
    pub fn settled(&mut self, part: Part, deciders: &Deciders) {
        if self.agreed.get(&part).is_some_and(|&n| n < deciders.number) {
            self.agreed.remove(&part);
        }
        if deciders.holds(self.me) {
            self.held.insert(part);
        } else {
            self.held.remove(&part);
        }
    }

    /// The most seats it takes: none if it leaves or is no candidate.
    fn own_bound(&self, candidates: &[WorkerId]) -> usize {
        match !self.leaving && candidates.contains(&self.me) {
            true => bound(self.parts, candidates.len()),
            false => 0,
        }
    }

    /// Whether it takes a seat in `part`, whose deciders are those of
    /// `number` now, with `candidates` in its view
    /// ([`Ask::Join`](super::Ask::Join)); it counts the seat from then on.
    pub fn takes(&mut self, part: Part, number: u64, must: bool, candidates: &[WorkerId]) -> bool {
        let bound = self.own_bound(candidates);
        if bound == 0 {
            return false;
        }
        if self.held.contains(&part) {
            return true;
        }
        let others = self.agreed.keys().filter(|&&p| p != part).count();
        let takes = must || self.held.len() + others < bound;
        if takes {
            let last = self.agreed.entry(part).or_default();
            *last = number.max(*last);
        }
        takes
    }

    /// The move that `part`, decided by `deciders` of which this worker is
    /// one, needs now, if any. `load` gives the seats of a worker by the
    /// part map. In this order:
    ///
    /// 1. this worker leaves: another takes its seat, or nobody if there is
    ///    none, down to a single decider;
    /// 2. a decider is gone and another worker can take its seat; without
    ///    one the deciders stay, since a crash never makes them fewer;
    /// 3. there are fewer deciders than [`DECIDERS`] and a worker to add.
    ///
    /// A part that needs none of these may be among those that
    /// [`gives`](Self::gives) names.
    pub fn plan(
        &self,
        part: Part,
        deciders: &Deciders,
        around: Around<'_>,
        load: impl Fn(WorkerId) -> usize,
    ) -> Option<Plan> {
        if !deciders.holds(self.me) || !self.held.contains(&part) {
            return None;
        }
        let follows = self.follows(deciders, around, load, true);
        if self.leaving {
            let plan = swapped(deciders, Some(self.me), follows);
            return (!plan.to.is_empty()).then_some(plan);
        }
        let gone = (deciders.members.iter().copied()).find(|w| around.gone.contains(w));
        let few = deciders.members.len() < DECIDERS;
        (follows.is_some() && (gone.is_some() || few)).then(|| swapped(deciders, gone, follows))
    }

    /// The seats that this worker gives away now: as many as it has above
    /// its bound, so all of them if it is no candidate. `known` gives a
    /// part's deciders and the workers around it.
    ///
    /// The part keeps as many deciders: a seat that nobody takes stays, so
    /// that state is never dropped because no worker takes itself for a
    /// candidate.
    pub fn gives<'a>(
        &self,
        known: impl Fn(Part) -> (&'a Deciders, Around<'a>),
        load: impl Fn(WorkerId) -> usize,
    ) -> Vec<(Part, Plan)> {
        let mut plans = Vec::new();
        for &part in self.held.iter().rev() {
            let (deciders, around) = known(part);
            let bound = self.own_bound(around.candidates);
            if self.leaving || plans.len() >= self.held.len().saturating_sub(bound) {
                break;
            }
            if !deciders.holds(self.me) || self.plan(part, deciders, around, &load).is_some() {
                continue;
            }
            let follows = self.follows(deciders, around, &load, bound == 0);
            if follows.is_some() {
                plans.push((part, swapped(deciders, Some(self.me), follows)));
            }
        }
        plans
    }

    /// Who takes a seat in a part: the first candidate with room, and if it
    /// `must` be filled and nobody has room, the first of all.
    fn follows(
        &self,
        deciders: &Deciders,
        around: Around<'_>,
        load: impl Fn(WorkerId) -> usize,
        must: bool,
    ) -> Option<(WorkerId, bool)> {
        let bound = bound(self.parts, around.candidates.len());
        let free = || (around.candidates.iter().copied()).filter(|&w| !deciders.holds(w));
        let room = free().find(|w| !around.refused.contains(w) && load(*w) < bound);
        let any = || free().next().filter(|_| must);
        room.map(|w| (w, false))
            .or_else(|| any().map(|w| (w, true)))
    }
}

/// The deciders without `out` and with the one that `follows`.
fn swapped(deciders: &Deciders, out: Option<WorkerId>, follows: Option<(WorkerId, bool)>) -> Plan {
    let stay = deciders.members.iter().copied().filter(|&w| Some(w) != out);
    Plan {
        to: super::sorted(stay.chain(follows.map(|f| f.0))),
        must: follows.is_some_and(|f| f.1),
    }
}
