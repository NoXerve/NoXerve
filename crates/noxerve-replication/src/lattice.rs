//! Join-semilattices: the carriers of monotone queries.
//!
//! A [`Lattice`] is a join-semilattice (S, ⊔, ⊥): ⊔ is associative,
//! commutative and idempotent, and ⊥, the [`Default`] value, is its
//! identity. Seen as a thin category, ⊔ is the coproduct and ⊥ the initial
//! object. Every lattice here is the join of its join-irreducible parts in
//! one way, so it has an optimal delta [`Lattice::delta`]: Δ(a, b) is the
//! join of the parts of `a` not below `b`, with Δ(a, b) ⊔ b = a ⊔ b, and no
//! smaller value does that.
//!
//! The carriers:
//!
//! | Carrier | Elements | Join | Parts |
//! |---|---|---|---|
//! | [`Set<T>`] | finite sets | union | single elements |
//! | [`Max<T>`] | a value of a chain, or none | the larger | the value |
//! | [`Min<T>`] | a value of a chain, or none | the smaller | the value |
//! | [`Pointwise<K, L>`] | finite functions K → L | key by key | one key with one part of its value |
//! | `(A, B)` | pairs | component by component | a part of either side |
//! | [`Map`] | the state kind `map` | the larger tag, key by key | single entries |
//!
//! [`Set<T>`] is the free join-semilattice on T: a function f: T → L into
//! any lattice extends in exactly one way to a join-preserving map
//! `Set<T> → L`, x ↦ ⊔ₜ f(t). That is why every function of the elements of
//! a set, a filter, an image or a fold into a lattice, gives a monotone
//! query ([`query`](crate::query)).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use crate::map::Map;

/// A join-semilattice whose least element ⊥ is its [`Default`] value.
///
/// Laws, each a property test in `tests/query_laws.rs`:
///
/// - a ⊔ (b ⊔ c) = (a ⊔ b) ⊔ c, a ⊔ b = b ⊔ a, a ⊔ a = a, ⊥ ⊔ a = a;
/// - [`join`](Self::join) reports whether the value strictly grew;
/// - Δ(a, b) ⊔ b = a ⊔ b, Δ(a, b) ≤ a, Δ(a, a) = ⊥.
pub trait Lattice: Clone + Debug + Default + PartialEq {
    /// `self ⊔= other`. Returns whether `self` changed: whether `other`
    /// was not already below it.
    fn join(&mut self, other: &Self) -> bool;

    /// The optimal delta Δ(self, base): the join of the parts of `self`
    /// that are not below `base`.
    fn delta(&self, base: &Self) -> Self;

    /// `self ⊔ other`, as a new value.
    fn joined(&self, other: &Self) -> Self {
        let mut j = self.clone();
        j.join(other);
        j
    }

    /// `self ≤ other` in the lattice's order: `other ⊔ self = other`.
    fn le(&self, other: &Self) -> bool {
        !other.clone().join(self)
    }

    /// Whether `self` is ⊥.
    fn is_bottom(&self) -> bool {
        *self == Self::default()
    }
}

/// A finite set under union: the free join-semilattice on `T`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Set<T: Ord>(BTreeSet<T>);

impl<T: Ord> Default for Set<T> {
    fn default() -> Self {
        Set(BTreeSet::new())
    }
}

impl<T: Ord + Clone + Debug> Set<T> {
    /// The empty set, ⊥.
    pub fn new() -> Self {
        Self::default()
    }

    /// The set holding `item` alone: a join-irreducible part.
    pub fn of(item: T) -> Self {
        Set(BTreeSet::from([item]))
    }

    /// Adds `item`. Returns whether it was new.
    pub fn insert(&mut self, item: T) -> bool {
        self.0.insert(item)
    }

    /// Whether `item` is in the set.
    pub fn contains(&self, item: &T) -> bool {
        self.0.contains(item)
    }

    /// The elements, in order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter()
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The elements that satisfy `keep`: a restriction, which preserves
    /// joins.
    pub fn restrict(&self, keep: impl Fn(&T) -> bool) -> Self {
        Set(self.0.iter().filter(|t| keep(t)).cloned().collect())
    }
}

impl<T: Ord> FromIterator<T> for Set<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Set(iter.into_iter().collect())
    }
}

impl<T: Ord> IntoIterator for Set<T> {
    type Item = T;
    type IntoIter = std::collections::btree_set::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<T: Ord + Clone + Debug> Lattice for Set<T> {
    fn join(&mut self, other: &Self) -> bool {
        let before = self.0.len();
        self.0.extend(other.0.iter().cloned());
        self.0.len() != before
    }

    fn delta(&self, base: &Self) -> Self {
        Set(self.0.difference(&base.0).cloned().collect())
    }
}

/// The largest value seen of a chain, or none (⊥).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Max<T>(pub Option<T>);

impl<T> Default for Max<T> {
    fn default() -> Self {
        Max(None)
    }
}

impl<T> Max<T> {
    /// The value `value`: a join-irreducible part.
    pub fn of(value: T) -> Self {
        Max(Some(value))
    }
}

impl<T: Ord + Clone + Debug> Lattice for Max<T> {
    fn join(&mut self, other: &Self) -> bool {
        if other.0 > self.0 {
            self.0.clone_from(&other.0);
            true
        } else {
            false
        }
    }

    fn delta(&self, base: &Self) -> Self {
        if self.0 > base.0 {
            self.clone()
        } else {
            Max(None)
        }
    }
}

/// The smallest value seen of a chain, or none (⊥). Its order is the
/// chain's, reversed: `Min(Some(a)) ≤ Min(Some(b))` when `b ≤ a`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Min<T>(pub Option<T>);

impl<T> Default for Min<T> {
    fn default() -> Self {
        Min(None)
    }
}

impl<T> Min<T> {
    /// The value `value`: a join-irreducible part.
    pub fn of(value: T) -> Self {
        Min(Some(value))
    }
}

impl<T: Ord> Min<T> {
    /// Whether `self` is strictly above `other` in the lattice's order.
    fn above(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => a < b,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

impl<T: Ord + Clone + Debug> Lattice for Min<T> {
    fn join(&mut self, other: &Self) -> bool {
        if other.above(self) {
            self.0.clone_from(&other.0);
            true
        } else {
            false
        }
    }

    fn delta(&self, base: &Self) -> Self {
        if self.above(base) {
            self.clone()
        } else {
            Min(None)
        }
    }
}

/// Finite functions from `K` to a lattice `L`, joined key by key: the
/// product of copies of `L` indexed by `K`, with finite support. A key
/// whose value is ⊥ is not stored, so two equal functions are equal
/// values.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pointwise<K: Ord, L>(BTreeMap<K, L>);

impl<K: Ord, L> Default for Pointwise<K, L> {
    fn default() -> Self {
        Pointwise(BTreeMap::new())
    }
}

impl<K: Ord + Clone + Debug, L: Lattice> Pointwise<K, L> {
    /// The function that is ⊥ everywhere.
    pub fn new() -> Self {
        Self::default()
    }

    /// The function that is `value` at `key` and ⊥ elsewhere.
    pub fn of(key: K, value: L) -> Self {
        let mut p = Self::new();
        p.insert(key, value);
        p
    }

    /// Joins `value` into the value at `key`. Returns whether it changed.
    pub fn insert(&mut self, key: K, value: L) -> bool {
        if value.is_bottom() {
            return false;
        }
        match self.0.get_mut(&key) {
            Some(old) => old.join(&value),
            None => {
                self.0.insert(key, value);
                true
            }
        }
    }

    /// The value at `key`, if it is not ⊥.
    pub fn get(&self, key: &K) -> Option<&L> {
        self.0.get(key)
    }

    /// The keys whose value is not ⊥, with their values, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &L)> {
        self.0.iter()
    }

    /// Number of keys whose value is not ⊥.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether every value is ⊥.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The keys that satisfy `keep`, with their values: a restriction,
    /// which preserves joins.
    pub fn restrict(&self, keep: impl Fn(&K) -> bool) -> Self {
        Pointwise(
            self.0
                .iter()
                .filter(|(k, _)| keep(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }
}

impl<K: Ord + Clone + Debug, L: Lattice> Lattice for Pointwise<K, L> {
    fn join(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for (k, v) in &other.0 {
            changed |= self.insert(k.clone(), v.clone());
        }
        changed
    }

    fn delta(&self, base: &Self) -> Self {
        Pointwise(
            self.0
                .iter()
                .filter_map(|(k, v)| {
                    let d = match base.0.get(k) {
                        Some(b) => v.delta(b),
                        None => v.clone(),
                    };
                    (!d.is_bottom()).then(|| (k.clone(), d))
                })
                .collect(),
        )
    }
}

/// The product of two lattices, joined component by component.
impl<A: Lattice, B: Lattice> Lattice for (A, B) {
    fn join(&mut self, other: &Self) -> bool {
        let a = self.0.join(&other.0);
        let b = self.1.join(&other.1);
        a || b
    }

    fn delta(&self, base: &Self) -> Self {
        (self.0.delta(&base.0), self.1.delta(&base.1))
    }
}

/// The state kind `map`: per key, the entry with the larger tag.
impl Lattice for Map {
    fn join(&mut self, other: &Self) -> bool {
        !self.merge(&other.to_delta()).is_empty()
    }

    fn delta(&self, base: &Self) -> Self {
        Map::from(Map::delta(self, base))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_is_ordered_by_the_reversed_chain() {
        let mut m = Min::of(5);
        assert!(m.join(&Min::of(3)));
        assert!(!m.join(&Min::of(4)));
        assert!(!m.join(&Min(None)));
        assert_eq!(m, Min::of(3));
        assert!(Min::of(4).le(&Min::of(3)));
        assert!(Min(None).le(&Min::of(9)));
        assert_eq!(Min::of(3).delta(&Min::of(4)), Min::of(3));
        assert_eq!(Min::of(4).delta(&Min::of(3)), Min(None));
    }

    #[test]
    fn pointwise_keeps_no_bottom_values() {
        let mut p: Pointwise<u8, Max<u8>> = Pointwise::new();
        assert!(!p.insert(1, Max(None)));
        assert!(p.is_empty());
        assert!(p.insert(1, Max::of(2)));
        assert!(!p.insert(1, Max::of(1)));
        assert_eq!(p.delta(&Pointwise::of(1, Max::of(2))), Pointwise::new());
        assert_eq!(p.delta(&Pointwise::new()), p);
    }
}
