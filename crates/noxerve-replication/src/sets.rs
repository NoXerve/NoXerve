//! The sets an object was kept on, and which of them a copy that lost its
//! state belongs to.
//!
//! A register key's replicas and a hold's voters are a set of workers. It
//! grows by steps that the set itself decides: a write quorum of the old
//! set `S` **seals** the new set `T` under one ballot, and only then is `T`
//! **installed** on its members. So the sets of one object are a chain, and
//! [`precedes`] orders it.
//!
//! A worker that lost its state may have belonged to any set of the chain,
//! and does not know which. A [`Search`] finds out. It starts at a set it
//! was told of, reads what the members of that set say of the object, each
//! from its own state ([`Placed`]), and follows the sets they name:
//!
//! 1. `D` is the widest **decided** set it knows: a set that a replica
//!    belongs to, awaits or grew from. It reads `n + 1 − q` others of `D`,
//!    where `n = |D|` and `q` is the smaller quorum.
//! 2. If one of them was installed in `D`, the copy takes what those
//!    installed there hold. If the seal with the largest ballot among them
//!    names a wider set `C`, it reads `C` too: one installed there makes
//!    `C` the widest decided set, and the search goes on from it.
//! 3. If none of them was installed in `D`, and `D` grew from `S`: a copy
//!    that `S` holds reads `S` too, and installs itself in `D` with what
//!    the seal with the largest ballot of `S` carries. A copy that `S` does
//!    not hold awaits the install.
//!
//! **Why that is enough.** Let the copy be `c`, and count what it answered
//! before the loss. Whoever answers the search **records** it first, and
//! names the recovery in every later answer, which makes `c`'s old answers
//! void. Any quorum of a set `X` that counts an old answer of `c` has
//! `q − 1` other members, so it shares a worker `x` with the `n + 1 − q`
//! others of `X` that were read. `x` was in the quorum before it answered
//! the search, and then its answer shows it; or after, and then its answer
//! to the quorum voids `c`'s.
//!
//! - *No set is missed.* If `c` was installed in a set `C` that grew from
//!   `D`, a write quorum of `D` had sealed `C` before. It shares a worker
//!   with those read of `D`, which names `C` or belongs to it. Among the
//!   seals read, the one with the largest ballot names `C`: a growth bids
//!   on a read quorum, which meets the write quorum that sealed `C`, and
//!   adopts the seal with the largest ballot it finds. `C` itself is read,
//!   so the same holds for the sets after it.
//! - *A wider set that nobody read was installed in* completed nothing that
//!   counts `c`, though it may be decided: `c` goes back to `D` with a
//!   copy of the seal, and an install moves it as any other.
//! - *A decided set that nobody read was installed in* completed nothing
//!   that counts `c` either, so `c` may begin there as any member that is
//!   installed late. What it begins with is the value sealed: since `D` is
//!   known to be **decided**, a write quorum of `S` sealed it under one
//!   ballot, one of them was read, and every seal of `S` with a larger
//!   ballot carries the same set and the same value. Of a set that is not
//!   known to be decided this does not hold: the seal with the largest
//!   ballot read may be one that no quorum ever voted for, while another
//!   growth is decided.
//! - *A member of `S` that has moved on* is installed in `D` or in a wider
//!   set. It shows no seal of `S`, and says where the object is now: the
//!   search follows it, and takes what it holds, by the second rule.
//!
//! One answer counts for nothing: that of a worker that lost its state and
//! has not found out itself ([`Answer::resolved`]). The sets it names are
//! followed all the same: it learned them of others.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

/// Whether the object was kept on `a` before it was kept on `b`: the one
/// order of an object's sets. Both are sorted. A growth only adds workers,
/// so it is inclusion.
pub fn precedes(a: &[WorkerId], b: &[WorkerId]) -> bool {
    a.len() < b.len() && a.iter().all(|w| b.binary_search(w).is_ok())
}

/// What one copy says of the object's sets.
pub trait Placed {
    /// Orders the rounds that seal a growth.
    type Ballot: Ord;

    /// The set the copy belongs to, or knows the object to be on, sorted;
    /// empty if it knows none.
    fn set(&self) -> &[WorkerId];

    /// The set that [`set`](Self::set) grew from, sorted; empty for the
    /// object's first set.
    fn from(&self) -> &[WorkerId];

    /// Whether the copy waits for the install of [`set`](Self::set), and
    /// holds nothing of it.
    fn is_awaiting(&self) -> bool;

    /// The growth of [`set`](Self::set) it sealed, or copied the seal of:
    /// the ballot and the new set.
    fn sealed(&self) -> Option<(Self::Ballot, &[WorkerId])>;
}

/// One worker's answer to a search.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Answer<P> {
    /// Whether the worker knows what it answered before: false after a
    /// loss of its state, until its own search ended.
    pub resolved: bool,
    /// What it holds.
    pub copy: P,
}

/// Where a copy belongs, as a [`Search`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Basis {
    /// To the set, with what the copies installed there hold; with nothing
    /// if there are none, in the object's first set.
    Installed,
    /// To the set, with what the seal with the largest ballot of the set
    /// it grew from carries.
    Sealed,
    /// To the set, whose install it awaits.
    Awaiting,
    /// To no set: the copy's worker is not a member.
    Outside,
}

/// What a [`Search`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found<'a, P> {
    /// The object's set, as far as anyone read knows.
    pub set: Vec<WorkerId>,
    /// The set it grew from; empty for a first set.
    pub from: Vec<WorkerId>,
    /// What the copy takes.
    pub basis: Basis,
    /// The copies it takes that from: those installed in `set`, or the one
    /// whose seal it takes. Empty if it takes nothing.
    pub copies: Vec<&'a P>,
}

/// What a [`Search`] does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next<'a, P> {
    /// It reads `set`, of whose members these have not answered yet. With
    /// none of them left the search cannot end: too many copies were lost.
    Read {
        /// The set read. A worker's answer counts for the set it was asked
        /// about only.
        set: Vec<WorkerId>,
        /// The members to ask.
        of: Vec<WorkerId>,
    },
    /// It ended.
    Found(Found<'a, P>),
}

/// The search for the set that worker `me`'s copy of an object belongs to.
/// See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Search<P> {
    me: WorkerId,
    /// The widest decided set known, and the one it grew from.
    at: (Vec<WorkerId>, Vec<WorkerId>),
    /// A set that only a request named: it counts once a quorum of it
    /// belongs to it.
    claimed: bool,
    /// What each member of each set read answered.
    read: BTreeMap<Vec<WorkerId>, BTreeMap<WorkerId, P>>,
}

impl<P: Placed> Search<P> {
    /// A search that starts at `set`, which others said the object is on,
    /// and which grew from `from` (empty for a first set).
    pub fn new(me: WorkerId, set: Vec<WorkerId>, from: Vec<WorkerId>) -> Self {
        Self {
            me,
            at: (set, from),
            claimed: false,
            read: BTreeMap::new(),
        }
    }

    /// A search that starts at `set`, which nobody but a request named: it
    /// ends once a quorum of `set` belongs to it, or the object is on a
    /// wider set.
    pub fn claimed(me: WorkerId, set: Vec<WorkerId>) -> Self {
        Self {
            claimed: true,
            ..Self::new(me, set, Vec::new())
        }
    }

    /// The widest decided set known.
    pub fn set(&self) -> &[WorkerId] {
        &self.at.0
    }

    /// Takes `from`'s answer to the request that read `asked`.
    pub fn take(&mut self, from: WorkerId, asked: &[WorkerId], answer: Answer<P>) {
        let Answer { resolved, copy } = answer;
        if from == self.me || asked.binary_search(&from).is_err() {
            return;
        }
        if precedes(&self.at.0, copy.set()) {
            self.at = (copy.set().to_vec(), copy.from().to_vec());
            self.claimed = false;
        } else if self.at.0 == copy.set() && self.at.1.is_empty() {
            self.at.1 = copy.from().to_vec();
        }
        if resolved {
            let read = self.read.entry(asked.to_vec()).or_default();
            // One asked again may have been installed since.
            if read
                .get(&from)
                .is_none_or(|c| precedes(c.set(), copy.set()))
            {
                read.insert(from, copy);
            }
        }
    }

    /// Every copy read that counts, of whatever set.
    pub fn copies(&self) -> impl Iterator<Item = &P> {
        self.read.values().flat_map(BTreeMap::values)
    }

    fn answers(&self, set: &[WorkerId]) -> impl Iterator<Item = &P> {
        self.read.get(set).into_iter().flat_map(BTreeMap::values)
    }

    /// The read of `set` that is still missing, if `set` was not read by
    /// `n + 1 − q` others.
    fn missing<'a>(&self, set: &[WorkerId], q: usize) -> Option<Next<'a, P>> {
        (self.answers(set).count() + q < set.len() + 1).then(|| self.rest(set))
    }

    fn rest<'a>(&self, set: &[WorkerId]) -> Next<'a, P> {
        let read = self.read.get(set);
        let answered = |w: &WorkerId| read.is_some_and(|r| r.contains_key(w));
        Next::Read {
            set: set.to_vec(),
            of: set
                .iter()
                .copied()
                .filter(|w| *w != self.me && !answered(w))
                .collect(),
        }
    }

    fn found<'a>(&self, basis: Basis, copies: Vec<&'a P>) -> Next<'a, P> {
        let (set, from) = self.at.clone();
        let (basis, copies) = match set.binary_search(&self.me) {
            Ok(_) => (basis, copies),
            Err(_) => (Basis::Outside, Vec::new()),
        };
        Next::Found(Found {
            set,
            from,
            basis,
            copies,
        })
    }

    /// What to do next, where `quorum` gives the smaller quorum of a set of
    /// a size.
    pub fn next(&self, quorum: impl Fn(usize) -> usize) -> Next<'_, P> {
        let (set, from) = &self.at;
        if let Some(read) = self.missing(set, quorum(set.len())) {
            return read;
        }
        let copies = self.read.values().flatten();
        let belongs = |(w, p): &(&WorkerId, &P)| {
            p.set() == set && !p.is_awaiting() && set.binary_search(w).is_ok()
        };
        let (belong, installed): (BTreeSet<WorkerId>, Vec<&P>) = copies.filter(belongs).unzip();
        if self.claimed && belong.len() < quorum(set.len()) {
            return self.rest(set);
        }
        if !installed.is_empty() || from.is_empty() {
            let newest = newest_seal(installed.iter().copied());
            if let Some((_, to)) = newest.and_then(Placed::sealed)
                && precedes(set, to)
                && let Some(read) = self.missing(to, quorum(to.len()))
            {
                return read;
            }
            return self.found(Basis::Installed, installed);
        }
        if from.binary_search(&self.me).is_err() {
            return self.found(Basis::Awaiting, Vec::new());
        }
        if let Some(read) = self.missing(from, quorum(from.len())) {
            return read;
        }
        match newest_seal(self.answers(from).filter(|p| p.set() == from)) {
            Some(p) if p.sealed().is_some_and(|(_, to)| to == set) => {
                self.found(Basis::Sealed, vec![p])
            }
            _ => self.rest(from),
        }
    }
}

/// Of `copies`, the one that keeps the seal with the largest ballot.
fn newest_seal<'a, P: Placed>(copies: impl Iterator<Item = &'a P>) -> Option<&'a P> {
    copies
        .filter(|p| p.sealed().is_some())
        .max_by_key(|p| p.sealed().map(|(ballot, _)| ballot))
}

#[cfg(test)]
mod tests;
