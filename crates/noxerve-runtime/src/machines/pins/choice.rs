//! Whom a worker asks as it catches up, which of the sets named for an
//! object it takes, and which first set it grants.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::{Input, NamedSet, Output, PinnedSet, Pins};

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
    /// set an operation of its worker completed on, a quorum of which holds
    /// the object, or for a hold the one first set its worker knows in use
    /// ([`Pins::firsts_in_use`]), `used`, so that the member grants no
    /// other first set and names that one instead; else the set placement
    /// gives. A register key's replica and a hold's voter take it from here,
    /// and the models alike. The worker keeps `used` in memory alone: a
    /// later start grants by placement (protocol, section 13, item 26).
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

    /// The set a member pinned to the first set `pinned` stands on: the one
    /// first set its worker knows in use, `in_use`, if that is another, so
    /// that it refuses its own pin, in memory alone, and names that set;
    /// else its pin. A pin that is not in use never grows into a second
    /// set beside one that is (protocol, voter set, rule 3).
    pub(crate) fn pin_in_use<'a, W: PartialEq>(
        pinned: &'a [W],
        in_use: Option<&'a [W]>,
    ) -> &'a [W] {
        in_use.filter(|u| !u.is_empty()).unwrap_or(pinned)
    }

    /// The first sets of hold `name` that workers in `scope` named as they
    /// answered this worker's catch-up, each with a worker that named it
    /// as pinned to it ([`Pins::firsts_in_use`]).
    pub(crate) fn hold_pins(
        &self,
        name: &str,
        scope: impl Fn(WorkerId) -> bool,
    ) -> Vec<(Vec<WorkerId>, WorkerId)> {
        let named = self.named(name).iter().filter(|(w, _)| scope(*w));
        let first = named.filter(|(_, p)| p.pinned && !p.is_grown());
        first.map(|(w, p)| (p.set.clone(), *w)).collect()
    }

    /// The first sets of an object known to be in use, sorted, each once:
    /// each that a majority of its members are known to be pinned to, by
    /// `pinned`, sets with a worker pinned to them, from any source (its own
    /// voter, a voter's answer, a catch-up), and each `certified`, which a
    /// majority granted; but none known to have grown, in `grown`, which
    /// lives on in the set it grew to. A first set a majority of whose
    /// members are pinned to it is never dropped (rule 7), and may have been
    /// granted: two of them are two sets in use, of which a worker holds
    /// neither (protocol, section 13, item 26). The runtime's hold and the
    /// models take them from here alike.
    pub(crate) fn firsts_in_use(
        pinned: impl IntoIterator<Item = (Vec<WorkerId>, WorkerId)>,
        certified: impl IntoIterator<Item = Vec<WorkerId>>,
        grown: impl IntoIterator<Item = Vec<WorkerId>>,
    ) -> Vec<Vec<WorkerId>> {
        let grown: BTreeSet<Vec<WorkerId>> = grown.into_iter().collect();
        let mut members: BTreeMap<Vec<WorkerId>, BTreeSet<WorkerId>> = BTreeMap::new();
        for (set, w) in pinned {
            if set.contains(&w) {
                members.entry(set).or_default().insert(w);
            }
        }
        let most = members
            .into_iter()
            .filter(|(set, w)| w.len() > set.len() / 2);
        let sets = most.map(|(set, _)| set).chain(certified);
        let sets = sets.filter(|set| !set.is_empty() && !grown.contains(set));
        let sets: BTreeSet<_> = sets.collect();
        sets.into_iter().collect()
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

impl Pins {
    /// Asks `workers` too, those not asked yet, while this worker catches
    /// up.
    pub(super) fn ask_also(&mut self, workers: &[WorkerId], out: &mut Vec<Output>) {
        let me = self.me;
        let Some(c) = self.catch_up.as_mut().filter(|c| !c.learned) else {
            return;
        };
        let Some(pending) = c.pending.as_mut() else {
            return;
        };
        let new: BTreeSet<WorkerId> = (workers.iter().copied())
            .filter(|&to| to != me && !self.asked.contains(&to))
            .collect();
        if self.declares {
            pending.extend(&new);
            self.awaited_grew.0.extend(&new);
        }
        for &to in &new {
            self.mark_asked(to);
        }
        if self.declares {
            self.ask_each(new.iter(), out);
        }
        // An answer whose view is now that of the workers asked counts.
        let waiting = self.own_grown();
        if !waiting.is_empty() {
            self.recount(waiting, out);
        }
    }

    /// A start in limbo that is admitted again, while it catches up, may
    /// learn only then that the group knew it, and lost its state: what it
    /// learns takes that in, and it asks the `members` listed now. Returns
    /// whether its catch-up was under way.
    pub(super) fn admitted_again(
        &mut self,
        members: &[WorkerId],
        lost: bool,
        out: &mut Vec<Output>,
    ) -> bool {
        let asking = self.catch_up.as_ref().filter(|c| c.pending.is_some());
        if !asking.is_some_and(|c| !c.learned) {
            return false;
        }
        self.lost |= lost;
        self.step(Input::Seen(members.to_vec()), out);
        self.ask_also(members, out);
        true
    }
}
