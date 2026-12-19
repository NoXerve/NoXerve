//! What workers name to each other in a catch-up: the pins of objects, and
//! whom they know.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

/// An object whose set is pinned: a register object or a hold, by name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Object {
    /// The register object of this name: a pin per key.
    Register(String),
    /// The hold of this name: one voter set.
    Hold(String),
}

/// A register key: its object's name and the key.
pub(crate) type Key = (String, Vec<u8>);

/// Where a pin is: the object, and a register's key; empty for a hold.
/// Answers name pins in this order.
pub(crate) type Place = (Object, Vec<u8>);

/// A set of workers, and the worker that named it.
pub(crate) type NamedSet = (WorkerId, PinnedSet);

/// A digest of a list of workers (`noxerve_replication::sets::digest`).
pub(crate) type Digest = [u8; 16];

/// One of the lists of workers that a worker keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum List {
    /// Its universe.
    Universe,
    /// Its view, with the worker that asks.
    View,
    /// The workers it knows to have lost their state, and when.
    Losses,
}

/// Whom a worker knows: the digest of each of its lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Digests {
    pub(crate) universe: Digest,
    pub(crate) view: Digest,
    pub(crate) losses: Digest,
}

/// Whether worker `me` leaves the pin to `set` out of an answer, whose view,
/// without the asker, is `view`: it is not in the set, and of those that are
/// so many are in that view that one of them is in every quorum of the set.
/// If the object was ever used on the set, one of them knows it.
pub(crate) fn leaves_out(
    me: WorkerId,
    set: &[WorkerId],
    sealed: &[WorkerId],
    view: impl Fn(WorkerId) -> bool,
) -> bool {
    let there = set.iter().filter(|w| view(**w)).count();
    !set.contains(&me) && !sealed.contains(&me) && there >= set.len() - set.len() / 2
}

/// A set a worker named in a listing.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PinnedSet {
    /// The set, sorted.
    pub(crate) set: Vec<WorkerId>,
    /// The set it grew from, sorted; empty for a first set.
    pub(crate) from: Vec<WorkerId>,
    /// Whether the worker that named it is pinned to it. One that is not
    /// learned it of another, and counts in no quorum of it.
    pub(crate) pinned: bool,
    /// Whether the worker that named it lost its state and cannot tell yet
    /// whether it is pinned to it, or to one of the `rivals`, or to none.
    pub(crate) unsure: bool,
    /// The other first sets that one was told of.
    pub(crate) rivals: Vec<Vec<WorkerId>>,
    /// The set that a growth of it seals, sorted; empty if the worker that
    /// named it sealed none, and for a hold, whose voters recover whatever
    /// was named.
    pub(crate) sealed: Vec<WorkerId>,
}

/// What a catch-up learned of a register key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Learned {
    /// The set it is pinned to ([`super::Pins::set_of`]).
    pub(crate) pin: PinnedSet,
    /// If that is a first set: the other first sets named. Only the replica
    /// of a worker that lost its state needs them, to tell which of them it
    /// was on (`noxerve_replication::sets`).
    pub(crate) rivals: Vec<Vec<WorkerId>>,
    /// This worker lost its state and may have held a replica of the key:
    /// someone named a set that holds it, or somebody is not heard yet. A
    /// growth installs a set only once a quorum of the one before sealed it,
    /// so with everyone heard, a set that held this worker was named.
    pub(crate) lost: bool,
}

impl Learned {
    pub(super) fn new(pin: PinnedSet, named: &[NamedSet], lost: bool) -> Self {
        let first = |p: &&PinnedSet| !pin.is_grown() && !p.is_grown() && p.set != pin.set;
        let rivals: BTreeSet<_> = (named.iter().map(|(_, p)| p).filter(first))
            .map(|p| p.set.clone())
            .filter(|set| !set.is_empty())
            .collect();
        Self {
            rivals: rivals.into_iter().collect(),
            lost,
            pin,
        }
    }
}

impl PinnedSet {
    /// Whether a growth reached it.
    pub(super) fn is_grown(&self) -> bool {
        !self.from.is_empty()
    }

    /// Whether `worker` is in it, or in the set that a growth of it seals.
    pub(crate) fn holds(&self, worker: WorkerId) -> bool {
        self.set.contains(&worker) || self.sealed.contains(&worker)
    }

    /// This set and its rivals, each as named alone.
    pub(super) fn each(mut self) -> impl Iterator<Item = Self> {
        let rivals = std::mem::take(&mut self.rivals);
        let rivals = rivals.into_iter().filter(|set| *set != self.set);
        let rivals: Vec<Self> = (rivals.map(|set| Self {
            set,
            unsure: true,
            ..Self::default()
        }))
        .collect();
        std::iter::once(self).chain(rivals)
    }

    /// A set no growth reached, named by a worker that is pinned to it, or
    /// that is unsure and was told of these `rivals` as well.
    pub(crate) fn told(set: Vec<WorkerId>, rivals: Option<Vec<Vec<WorkerId>>>) -> Self {
        Self {
            pinned: rivals.is_none(),
            unsure: rivals.is_some(),
            rivals: rivals.unwrap_or_default(),
            ..Self::first(set)
        }
    }

    /// A set no growth reached, named by a worker pinned to it.
    pub(crate) fn first(set: Vec<WorkerId>) -> Self {
        Self {
            set,
            pinned: true,
            ..Self::default()
        }
    }
}
