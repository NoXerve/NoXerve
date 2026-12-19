//! Which workers decide for a part, so that no worker sits in many more
//! parts than another.
//!
//! A worker has a **seat** in each part that it decides for. With `n`
//! workers, `p` parts and `k` deciders each, no worker needs more than
//! `⌈k · p / n⌉` seats ([`bound`]): below twice the mean as long as there
//! are fewer than `2 · k · p` workers.
//!
//! A worker knows its own seats exactly, and those of the others from the
//! part map, which may be out of date. The map only suggests whom to ask.
//! Two rules need no map:
//!
//! - a worker refuses a seat above its bound ([`Seats::takes`]), and counts
//!   the seats it agreed to before they are installed;
//! - for balance alone, only a worker above its own bound gives a seat
//!   away, and only one that has room takes it.
//!
//! **Law (it comes to rest).** While no worker joins or leaves, each such
//! move takes a seat from a worker with too many and gives it to one with
//! room, so the sum of the seats above the bound falls with each move, and
//! there are finitely many, whatever the maps say.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use noxerve_placement::WorkerId;

use super::{Deciders, Part};

/// How many deciders a part has once there are as many workers.
pub const DECIDERS: usize = 3;

/// The most seats a worker needs, of `parts` parts among `workers`.
pub fn bound(parts: NonZeroU32, workers: usize) -> usize {
    let seats = DECIDERS * usize::try_from(parts.get()).unwrap_or(usize::MAX / DECIDERS);
    seats.div_ceil(workers.max(1))
}

/// The workers as this one sees them, for one part.
#[derive(Clone, Copy, Debug)]
pub struct Around<'a> {
    /// The live workers that are not leaving, this one included unless it
    /// leaves, in the order placement ranks them for the part.
    pub ranked: &'a [WorkerId],
    /// The workers that are dead or have left.
    pub gone: &'a BTreeSet<WorkerId>,
    /// Those that refused a seat in this part since the view last changed.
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
        self.agreed.clear();
    }

    /// Whether it has no seat left, so that it may go.
    pub fn is_vacated(&self) -> bool {
        self.held.is_empty()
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

    /// Whether it takes a seat in `part`, whose deciders are those of
    /// `number` now, with `workers` workers in view
    /// ([`Ask::Join`](super::Ask::Join)); it counts the seat from then on.
    pub fn takes(&mut self, part: Part, number: u64, must: bool, workers: usize) -> bool {
        if self.leaving {
            return false;
        }
        let others = self.agreed.keys().filter(|&&p| p != part).count();
        let room = self.held.len() + others < bound(self.parts, workers);
        let takes = self.held.contains(&part) || must || room;
        if takes && !self.held.contains(&part) {
            self.agreed.insert(part, number);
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
    /// 3. there are fewer deciders than [`DECIDERS`] and a worker to add;
    /// 4. this worker has more seats than its bound, and another has room.
    pub fn plan(
        &self,
        part: Part,
        deciders: &Deciders,
        around: Around<'_>,
        load: impl Fn(WorkerId) -> usize,
    ) -> Option<Plan> {
        if !deciders.holds(self.me) {
            return None;
        }
        let bound = bound(self.parts, around.ranked.len());
        let free = || (around.ranked.iter().copied()).filter(|&w| !deciders.holds(w));
        let room = free().find(|w| !around.refused.contains(w) && load(*w) < bound);
        let without = |out: Option<WorkerId>, add: Option<(WorkerId, bool)>| {
            let stay = deciders.members.iter().copied().filter(|&w| Some(w) != out);
            Plan {
                to: super::sorted(stay.chain(add.map(|a| a.0))),
                must: add.is_some_and(|a| a.1),
            }
        };
        // Where nobody has room, the seat goes by rank alone.
        let filled = room
            .map(|w| (w, false))
            .or(free().next().map(|w| (w, true)));
        if self.leaving {
            let plan = without(Some(self.me), filled);
            return (!plan.to.is_empty()).then_some(plan);
        }
        let gone = (deciders.members.iter().copied()).find(|w| around.gone.contains(w));
        if gone.is_some() && filled.is_some() {
            return Some(without(gone, filled));
        }
        if deciders.members.len() < DECIDERS && filled.is_some() {
            return Some(without(None, filled));
        }
        let over = part_is_given(self, part, bound);
        (over && room.is_some()).then(|| without(Some(self.me), room.map(|w| (w, false))))
    }
}

/// Whether `part` is one of the seats that a worker above its bound gives
/// away: those with the largest numbers, as many as it has too many. So it
/// does not give away more at once than it has to.
fn part_is_given(seats: &Seats, part: Part, bound: usize) -> bool {
    let too_many = seats.held.len().saturating_sub(bound);
    seats.held.iter().rev().take(too_many).any(|&p| p == part)
}
