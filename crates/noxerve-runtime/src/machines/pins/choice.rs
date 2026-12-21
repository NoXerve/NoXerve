//! Whom a worker asks as it catches up, which of the sets named for an
//! object it takes, and which first set it grants.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{NamedSet, PinnedSet, Pins};

impl Pins {
    /// Whom a start that has not caught up asks: those its admission
    /// `listed`, and those that earlier starts which did not catch up
    /// either were listed or `asked`, as stored, other than `me`; sorted.
    /// The runtime and the models take the list from here alike.
    pub(crate) fn catch_up_asks(
        me: WorkerId,
        listed: &[WorkerId],
        asked: impl IntoIterator<Item = WorkerId>,
    ) -> Vec<WorkerId> {
        let mut asks = listed.to_vec();
        asks.extend(asked.into_iter().filter(|w| *w != me));
        asks.sort_unstable();
        asks.dedup();
        asks
    }

    /// The first set a member of an object that is not pinned grants: the
    /// set an operation of its worker completed on, `used`, a quorum of
    /// which holds the object, so that the member grants no other first set
    /// and names that one instead; else the set placement gives. A register
    /// key's replica and a hold's voter take it from here, and the models
    /// alike. The worker keeps `used` in memory alone: a later start grants
    /// by placement (protocol, section 13, item 26).
    pub(crate) fn first_granted<W, S: AsRef<[W]>>(
        used: Option<S>,
        placed: impl FnOnce() -> S,
    ) -> First<S> {
        match used.filter(|u| !u.as_ref().is_empty()) {
            Some(used) => First::Used(used),
            None => First::Placed(placed()),
        }
    }

    /// The set an object is pinned to, of those `named` for it as this
    /// worker caught up, each by a worker pinned to it or that used it.
    ///
    /// A set a growth reached is newer than every set it did not, and the
    /// widest is the newest. Among first sets, more than one can be named:
    /// a member pins the set it grants itself before it learns of another,
    /// and then uses the other. One that a majority of its own members named
    /// is the object's; two of those are the object's before and after a
    /// move, and the widest is the newest. Else, one that a majority of its
    /// members may be pinned to, counting those that were not heard, those
    /// that cannot tell, and this worker if it lost its state, may be in
    /// use: one without this worker first, since a wrong choice counts in no
    /// quorum of it.
    ///
    /// A set that only this worker's own vote could bring to a majority is
    /// not in use, and no pin: this worker accepts a first set by rule 3,
    /// with everyone it heard of in view. Taking one here could complete a
    /// set placed without some of them, while they complete another.
    pub(crate) fn set_of(&self, named: &[NamedSet]) -> Option<PinnedSet> {
        let widest = |sets: Vec<&PinnedSet>| {
            sets.into_iter()
                .max_by(|a, b| {
                    let by = |p: &PinnedSet| p.set.len();
                    by(a).cmp(&by(b)).then_with(|| b.set.cmp(&a.set))
                })
                .cloned()
        };
        if let Some(p) = widest(
            named
                .iter()
                .map(|(_, p)| p)
                .filter(|p| p.is_grown())
                .collect(),
        ) {
            return Some(p);
        }
        let pinned = |p: &PinnedSet| {
            named
                .iter()
                .filter(|(w, n)| n.pinned && n.set == p.set && p.set.contains(w))
                .count()
        };
        let unsure = |w: WorkerId| named.iter().any(|(n, p)| *n == w && p.unsure);
        // One that lost its state since it named the set counts once.
        let may_be = |w: WorkerId, p: &PinnedSet| {
            let silent = match w == self.me {
                true => self.lost,
                false => !self.heard.contains_key(&w) || unsure(w),
            };
            silent
                || named
                    .iter()
                    .any(|(n, q)| *n == w && q.pinned && q.set == p.set)
        };
        let majority = |p: &PinnedSet, n: usize| n > p.set.len() / 2;
        let of = |keep: &dyn Fn(&PinnedSet) -> bool| {
            widest(named.iter().map(|(_, p)| p).filter(|p| keep(p)).collect())
        };
        let possible = |p: &PinnedSet| {
            let may = p.set.iter().filter(|w| may_be(**w, p)).count();
            majority(p, may)
        };
        of(&|p| majority(p, pinned(p)))
            .or_else(|| of(&|p| possible(p) && !p.set.contains(&self.me)))
            .or_else(|| of(&possible))
    }

    /// The voter set of hold `name`, of those the workers `scope` takes
    /// named as this worker caught up.
    pub(crate) fn hold_set(
        &self,
        name: &str,
        scope: impl Fn(WorkerId) -> bool,
    ) -> Option<PinnedSet> {
        let mut named = self.named(name).to_vec();
        named.retain(|(w, _)| scope(*w));
        self.set_of(&named)
    }

    /// The workers that named `set` for hold `name`.
    pub(crate) fn hold_namers(&self, name: &str, set: &[WorkerId]) -> Vec<WorkerId> {
        let named = self.named(name).iter();
        let named = named.filter(|(_, p)| p.set == set);
        named.map(|(w, _)| *w).collect()
    }

    /// Every set that the workers `scope` takes named for hold `name`.
    pub(crate) fn hold_named(
        &self,
        name: &str,
        scope: impl Fn(WorkerId) -> bool,
    ) -> BTreeSet<(Vec<WorkerId>, Vec<WorkerId>)> {
        let named = self.named(name).iter().filter(|(w, _)| scope(*w));
        named
            .map(|(_, p)| (p.set.clone(), p.from.clone()))
            .collect()
    }
}

/// The first set a member that is not pinned grants ([`Pins::first_granted`]).
pub(crate) enum First<S> {
    /// One an operation of its worker completed on.
    Used(S),
    /// The one placement gives.
    Placed(S),
}

impl<S> First<S> {
    pub(crate) fn set(self) -> S {
        match self {
            First::Used(set) | First::Placed(set) => set,
        }
    }

    pub(crate) fn used(self) -> Option<S> {
        match self {
            First::Used(set) => Some(set),
            First::Placed(_) => None,
        }
    }
}
