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
//!
//! **First sets.** Nothing decides an object's first set: a worker belongs
//! to the one it first grants a request, and it is the object's once a
//! quorum of it belongs to it. A worker that missed the first requests and
//! learned of a newcomer since may belong to another one alone. So a first
//! set that a copy names is a **candidate**, and any decided set outranks
//! it. The search reads `n + 1 − q` others of each candidate. If too many of
//! them lost their state for that, the candidate drops out, as long as a
//! worker outside it belongs to a wider one: that worker joined later, asked
//! everyone, and found that no quorum belonged to the smaller one. A
//! candidate is **possible** if a quorum of it may belong to it, counting `c` and
//! those whose answers are missing.
//!
//! 1. One that a quorum belongs to without `c` is the object's.
//! 2. So is a possible one of which a copy **proves** a quorum
//!    ([`Placed::proves_quorum`]): it holds what an operation stores only
//!    once a quorum of the set let it through. A write that completed left
//!    such a copy in every quorum, so the set it completed on is found.
//! 3. If none is possible, the object has no set that `c` voted for, and
//!    `c` belongs to none of them: it is as free as a worker that never had
//!    a request.
//! 4. If one alone is possible, and it is the one that placement gives over
//!    everyone `c` knows ([`Search::places`]), `c` belongs to it: it would
//!    accept that set from any first request. So it does if that one has
//!    fewer than `q + 1` members, other than a set of one, and every other
//!    member belongs to it, whatever placement gives now: every quorum of
//!    it holds a member other than `c`, and all of those answered, so what
//!    a quorum of it completed one of them shows; and no other set is
//!    possible, so `c`'s vote completes none beside it. A set of two that
//!    the key was first used on, before the group grew, is one. A set of
//!    one is not: its member alone knows it (protocol, section 13, item
//!    26).
//! 5. Else `c` waits, and answers nothing, until it finds one of the above.
//!
//! Rule 5 is for a **stray** set: too few workers belonged to it, and those
//! that joined since found that and dropped it. To `c` it looks like a set
//! that a quorum belonged to with a vote of `c`'s own. If `c` took it, its
//! vote could complete a set while the object is used on another. Once a
//! quorum belongs to another set, the stray one never was the object's: a
//! worker of that quorum joined after the stray set was first placed, asked
//! everyone who may have voted for it, and found no quorum possible.
//!
//! So a search completes no set by a vote that nobody can vouch for. What
//! that costs is an object that waits: one that no write completed on, and
//! that placement gives another set since.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

/// A digest of the set of these workers, given in ascending order: two sets
/// with one digest are the same.
pub fn digest(workers: impl IntoIterator<Item = WorkerId>) -> [u8; 16] {
    let mut h = blake3::Hasher::new_derive_key("noxerve 2026 worker set");
    for w in workers {
        h.update(&w.to_be_bytes());
    }
    short(&h)
}

/// A digest of the names of the register objects and the holds that a
/// worker declares, each in ascending order.
pub fn digest_names(registers: &[String], holds: &[String]) -> [u8; 16] {
    let mut h = blake3::Hasher::new_derive_key("noxerve 2026 pinned objects");
    for names in [registers, holds] {
        h.update(&(names.len() as u64).to_be_bytes());
        for name in names {
            h.update(&(name.len() as u64).to_be_bytes());
            h.update(name.as_bytes());
        }
    }
    short(&h)
}

fn short(h: &blake3::Hasher) -> [u8; 16] {
    let mut out = [0; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

/// Whether the object was kept on `a` before it was kept on `b`: the one
/// order of an object's sets. Both are sorted. A growth only adds workers,
/// so it is inclusion.
pub fn precedes(a: &[WorkerId], b: &[WorkerId]) -> bool {
    a.len() < b.len() && a.iter().all(|w| b.binary_search(w).is_ok())
}

/// Whether a copy whose moves passed through the sets `passed` (its first
/// set and each set they went to) passed through `set`: the one check of
/// an object's lineage. Sets of one lineage are the same lists of members,
/// so equal lists are the same set only along the moves that made them.
pub fn passed_through<'a>(
    mut passed: impl Iterator<Item = &'a [WorkerId]>,
    set: &[WorkerId],
) -> bool {
    passed.any(|s| s == set)
}

/// Whether a member pinned to `pinned`, through the sets `passed` of its
/// moves, may take part in a move of the object from the set `from`: its
/// moves passed through `from`, or its pin is inside `from`, as a set
/// `from` grew from is. Sets only grow along a lineage, so a set of
/// another lineage, also one of the members of the set the move goes to,
/// is neither; its members keep their own epochs or values, which no
/// floor of the move reaches, and a move into it would grant an epoch
/// twice (protocol, voter set, moves).
pub fn on_lineage<'a>(
    pinned: &[WorkerId],
    passed: impl Iterator<Item = &'a [WorkerId]>,
    from: &[WorkerId],
) -> bool {
    pinned.iter().all(|w| from.contains(w)) || passed_through(passed, from)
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

    /// Whether the copy shows that a quorum belonged to
    /// [`set`](Self::set), a first set: it holds something that is stored
    /// only once a quorum of the set answered.
    fn proves_quorum(&self) -> bool;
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
    /// The object's set, as far as anyone read knows; empty if it has none
    /// that this worker's copy belonged to.
    pub set: Vec<WorkerId>,
    /// The set it grew from; empty for a first set.
    pub from: Vec<WorkerId>,
    /// What the copy takes.
    pub basis: Basis,
    /// The copies it takes that from, each with the worker that holds it:
    /// those installed in `set`, or the one whose seal it takes. Empty if it
    /// takes nothing. A worker that was read for several sets is here with
    /// each of its answers.
    pub copies: Vec<(WorkerId, &'a P)>,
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
    grown: Option<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// The first sets named.
    firsts: BTreeSet<Vec<WorkerId>>,
    /// The first set that placement gives over everyone this worker knows.
    placed: Vec<WorkerId>,
    /// The search began with a set that only a request named: a first set
    /// counts once a quorum belongs to it.
    claimed: bool,
    /// What each member of each set read answered.
    read: BTreeMap<Vec<WorkerId>, BTreeMap<WorkerId, P>>,
    /// The workers that answered that they lost their state.
    lost: BTreeSet<WorkerId>,
    /// Whether a set with fewer than `q + 1` members counts once every
    /// other member belongs to it (rule 1); off only where a check plants
    /// the rule's absence.
    small: bool,
}

impl<P: Placed> Search<P> {
    /// A search that starts at `set`, which others said the object is on,
    /// and which grew from `from` (empty for a first set).
    pub fn new(me: WorkerId, set: Vec<WorkerId>, from: Vec<WorkerId>) -> Self {
        let mut this = Self {
            me,
            grown: None,
            firsts: BTreeSet::new(),
            placed: Vec::new(),
            claimed: false,
            read: BTreeMap::new(),
            lost: BTreeSet::new(),
            small: true,
        };
        this.name(&set, &from);
        this
    }

    /// A search that starts at `set`, which nobody but a request named: it
    /// ends once a quorum of `set` belongs to it, or the object is on
    /// another set.
    pub fn claimed(me: WorkerId, set: Vec<WorkerId>) -> Self {
        Self {
            claimed: true,
            ..Self::new(me, set, Vec::new())
        }
    }

    /// Takes in that others said the object is on `set`, which grew from
    /// `from` (empty for a first set).
    pub fn name(&mut self, set: &[WorkerId], from: &[WorkerId]) {
        if set.is_empty() {
        } else if from.is_empty() {
            self.firsts.insert(set.to_vec());
        } else if (self.grown.as_ref()).is_none_or(|(known, _)| precedes(known, set)) {
            self.grown = Some((set.to_vec(), from.to_vec()));
        }
    }

    /// Counts no set with fewer than `q + 1` members by its other members
    /// alone, as the search once did, for a check that plants that.
    #[doc(hidden)]
    pub fn without_small_sets(&mut self) {
        self.small = false;
    }

    /// Says which first set placement gives the object over everyone this
    /// worker knows, the members of the sets named among them, sorted.
    pub fn places(&mut self, set: &[WorkerId]) {
        self.placed = set.to_vec();
    }

    /// The sets the object may be on, as far as is known: the widest
    /// decided one, or else each first set named.
    pub fn sets(&self) -> Vec<&[WorkerId]> {
        match &self.grown {
            Some((set, _)) => vec![set],
            None => self.firsts.iter().map(Vec::as_slice).collect(),
        }
    }

    /// Takes `from`'s answer to the request that read `asked`.
    pub fn take(&mut self, from: WorkerId, asked: &[WorkerId], answer: Answer<P>) {
        let Answer { resolved, copy } = answer;
        if from == self.me || asked.binary_search(&from).is_err() {
            return;
        }
        self.name(copy.set(), copy.from());
        if !resolved {
            self.lost.insert(from);
            return;
        }
        self.lost.remove(&from);
        let read = self.read.entry(asked.to_vec()).or_default();
        // One asked again may have been installed since.
        if read
            .get(&from)
            .is_none_or(|c| precedes(c.set(), copy.set()))
        {
            read.insert(from, copy);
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

    fn found<'a>(
        &self,
        (set, from): (&[WorkerId], &[WorkerId]),
        basis: Basis,
        copies: Vec<(WorkerId, &'a P)>,
    ) -> Next<'a, P> {
        let (set, from) = (set.to_vec(), from.to_vec());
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

    /// What `w` says of the object's sets, in whatever read.
    fn heard(&self, w: WorkerId) -> impl Iterator<Item = &P> {
        self.read.values().filter_map(move |r| r.get(&w))
    }

    /// The first set the object is on, as far as this worker's copy goes,
    /// or what to read to tell. See the module documentation.
    fn first(&self, quorum: &impl Fn(usize) -> usize) -> Result<&[WorkerId], Next<'_, P>> {
        let others = |set: &'_ Vec<WorkerId>| {
            let others = set.iter().copied().filter(|w| *w != self.me);
            others.collect::<Vec<_>>()
        };
        // It belongs to a first set its lineage passed through: the one it
        // is pinned to, or the one its pin grew from.
        let belongs = |w: &WorkerId, set: &Vec<WorkerId>| {
            self.heard(*w).any(|p| {
                let first = if p.from().is_empty() {
                    p.set()
                } else {
                    p.from()
                };
                passed_through(std::iter::once(first), set)
            })
        };
        let votes = |set: &Vec<WorkerId>| others(set).iter().filter(|w| belongs(w, set)).count();
        // A set with fewer than `q + 1` members, but for a set of one,
        // that every other member belongs to: every quorum of it holds a
        // member other than this copy, and all of those answered (rule 4).
        let all_others = |set: &Vec<WorkerId>| {
            let others = others(set);
            let small = self.small && set.len() > 1 && set.len() <= quorum(set.len());
            small && others.len() + 1 == set.len() && votes(set) == others.len()
        };
        let open = |set: &Vec<WorkerId>| {
            let mut open = others(set);
            open.retain(|w| self.heard(*w).next().is_none());
            open
        };
        // A worker outside a set that belongs to a wider one found no quorum
        // of the smaller one when it joined.
        let outrun = |set: &Vec<WorkerId>| {
            let wider = self.firsts.iter().filter(|s| s.len() > set.len());
            wider
                .flat_map(|s| others(s).into_iter().map(move |w| (w, s)))
                .any(|(w, s)| !set.contains(&w) && belongs(&w, s))
        };
        // Every candidate is read as far as anyone can answer, and only then
        // one that too few can answer for is dropped, or waited for.
        let mut all: Vec<&Vec<WorkerId>> = self.firsts.iter().collect();
        let short = |set: &Vec<WorkerId>| self.missing(set, quorum(set.len()));
        let answerable = |read: &Next<'_, P>| match read {
            Next::Read { of, .. } => of.iter().any(|w| !self.lost.contains(w)),
            Next::Found(_) => false,
        };
        let chosen = |s: &&&Vec<WorkerId>| short(s).is_none() && votes(s) >= quorum(s.len());
        if let Some(set) = all.iter().find(chosen) {
            return Ok(set);
        }
        if let Some(read) = all.iter().filter_map(|s| short(s)).find(answerable) {
            return Err(read);
        }
        all.retain(|s| self.claimed || short(s).is_none() || !outrun(s));
        if let Some(read) = all.iter().find_map(|s| short(s)) {
            return Err(read);
        }
        if self.claimed {
            let left = all.iter().copied().find(|s| !open(s).is_empty());
            return Err(self.rest(left.map_or_else(|| widest(&all), Vec::as_slice)));
        }
        let mine = |s: &Vec<WorkerId>| usize::from(s.contains(&self.me));
        let mut possible = all.clone();
        possible.retain(|s| votes(s) + mine(s) + open(s).len() >= quorum(s.len()));
        let proven = |set: &&Vec<WorkerId>| {
            let copies = others(set).into_iter().flat_map(|w| self.heard(w));
            let mut of_set = copies.filter(|p| p.set() == *set && p.from().is_empty());
            of_set.any(Placed::proves_quorum)
        };
        let decided: Vec<_> = all.iter().copied().filter(proven).collect();
        let completes = |s: &Vec<WorkerId>| votes(s) + mine(s) >= quorum(s.len());
        match (decided.as_slice(), possible.as_slice()) {
            ([set], _) if possible.contains(set) => return Ok(set),
            ([], [set]) if (**set == self.placed || all_others(set)) && completes(set) => {
                return Ok(set);
            }
            _ => {}
        }
        // Those that lost their state too wait for the first of them.
        let waits = |w: &WorkerId| !self.lost.contains(w) || *w < self.me;
        if let Some(set) = possible.iter().find(|s| open(s).iter().any(waits)) {
            return Err(self.rest(set));
        }
        match (decided.as_slice(), possible.as_slice()) {
            ([], []) => Ok(&[]),
            ([], [set]) if **set == self.placed => Ok(set),
            _ => Err(self.rest(widest(&all))),
        }
    }

    /// What to do next, where `quorum` gives the smaller quorum of a set of
    /// a size.
    pub fn next(&self, quorum: impl Fn(usize) -> usize) -> Next<'_, P> {
        let (set, from): (&[WorkerId], &[WorkerId]) = match &self.grown {
            Some((set, from)) => (set, from),
            None => match self.first(&quorum) {
                Ok(set) => (set, &[]),
                Err(read) => return read,
            },
        };
        let at = (set, from);
        if set.is_empty() {
            return self.found(at, Basis::Outside, Vec::new());
        }
        if let Some(read) = self.missing(set, quorum(set.len())) {
            return read;
        }
        // One that took a set the object grew to for its first one was not
        // installed there.
        let belongs = |(w, p): &(&WorkerId, &P)| {
            p.set() == set
                && !p.is_awaiting()
                && p.from().is_empty() == from.is_empty()
                && set.binary_search(w).is_ok()
        };
        let copies = self.read.values().flatten().filter(belongs);
        let installed: Vec<(WorkerId, &P)> = copies.map(|(w, p)| (*w, p)).collect();
        if !installed.is_empty() || from.is_empty() {
            let newest = newest_seal(installed.iter().copied());
            if let Some((_, to)) = newest.and_then(|(_, p)| p.sealed())
                && precedes(set, to)
                && let Some(read) = self.missing(to, quorum(to.len()))
            {
                return read;
            }
            return self.found(at, Basis::Installed, installed);
        }
        if from.binary_search(&self.me).is_err() {
            return self.found(at, Basis::Awaiting, Vec::new());
        }
        if let Some(read) = self.missing(from, quorum(from.len())) {
            return read;
        }
        let of_from = self.read.get(from).into_iter().flatten();
        match newest_seal((of_from.map(|(w, p)| (*w, p))).filter(|(_, p)| p.set() == from)) {
            Some((w, p)) if p.sealed().is_some_and(|(_, to)| to == set) => {
                self.found(at, Basis::Sealed, vec![(w, p)])
            }
            _ => self.rest(from),
        }
    }
}

/// The set of `sets` with the most workers, the last of those in their order.
fn widest<'a>(sets: &[&'a Vec<WorkerId>]) -> &'a [WorkerId] {
    let widest = sets.iter().max_by_key(|set| set.len());
    widest.map_or(&[], |set| set.as_slice())
}

/// Of `copies`, the one that keeps the seal with the largest ballot.
fn newest_seal<'a, P: Placed>(
    copies: impl Iterator<Item = (WorkerId, &'a P)>,
) -> Option<(WorkerId, &'a P)> {
    copies
        .filter(|(_, p)| p.sealed().is_some())
        .max_by_key(|(_, p)| p.sealed().map(|(ballot, _)| ballot))
}

#[cfg(test)]
mod tests;
