//! Z-sets: the abelian group of changes, and the edge that derives them
//! from lattice deltas.
//!
//! A [`ZSet<T>`] is a finite function from rows `T` to nonzero integer
//! weights: the free abelian group on `T`. An insert is weight +1, a
//! removal −1, and an overwrite a removal plus an insert. Weights are
//! integers modulo 2⁶⁴, which form a commutative ring, so every law below
//! holds exactly, even on overflow.
//!
//! Lattice deltas are idempotent: a delta delivered twice changes nothing
//! the second time. Z-sets are not: a change added twice counts twice. So a
//! Z-set never crosses a hop between workers. It is derived where the
//! state it describes is held, by the **edge** ([`Rows::edge`]): given the
//! integrated state x and an incoming lattice delta δ, the edge returns
//! rows(x ⊔ δ) − rows(x), the net change of the rows, and moves x to
//! x ⊔ δ. A duplicate delta inflates nothing and so yields the zero
//! change. Laws, each a property test in `tests/query_laws.rs`:
//!
//! - (ZSet, +, 0) is an abelian group: associative, commutative, with 0 as
//!   identity and −z as the inverse of z;
//! - edge(x, δ) = rows(x ⊔ δ) − rows(x);
//! - edge(x ⊔ δ, δ) = 0: a duplicate delivery yields nothing;
//! - the changes the edge returns add up to the rows of the state it
//!   reached: rows(x₀) + Σ edge = rows(xₙ).

use std::collections::BTreeMap;
use std::fmt::Debug;

use crate::lattice::{Lattice, Max, Min, Pointwise, Set};
use crate::map::Map;

/// An abelian group whose zero is its [`Default`] value.
pub trait Group: Clone + Debug + Default + PartialEq {
    /// `self += other`.
    fn add(&mut self, other: &Self);

    /// The inverse −self.
    fn neg(&self) -> Self;

    /// `self + other`, as a new value.
    fn plus(&self, other: &Self) -> Self {
        let mut s = self.clone();
        s.add(other);
        s
    }

    /// `self − other`, as a new value.
    fn minus(&self, other: &Self) -> Self {
        self.plus(&other.neg())
    }

    /// Whether `self` is zero.
    fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// A finite function from rows to nonzero weights: the free abelian group
/// on `T`. A row whose weight is zero is not stored, so equal functions
/// are equal values, whatever order the changes were added in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ZSet<T: Ord>(BTreeMap<T, i64>);

impl<T: Ord> Default for ZSet<T> {
    fn default() -> Self {
        ZSet(BTreeMap::new())
    }
}

impl<T: Ord + Clone + Debug> ZSet<T> {
    /// The zero change.
    pub fn new() -> Self {
        Self::default()
    }

    /// The row `row` with weight +1: an insert.
    pub fn of(row: T) -> Self {
        Self::weighted(row, 1)
    }

    /// The row `row` with weight `weight`.
    pub fn weighted(row: T, weight: i64) -> Self {
        let mut z = Self::new();
        z.insert(row, weight);
        z
    }

    /// Adds `weight` to the weight of `row`.
    pub fn insert(&mut self, row: T, weight: i64) {
        if weight == 0 {
            return;
        }
        match self.0.get_mut(&row) {
            Some(w) => {
                *w = w.wrapping_add(weight);
                if *w == 0 {
                    self.0.remove(&row);
                }
            }
            None => {
                self.0.insert(row, weight);
            }
        }
    }

    /// The weight of `row`; zero if absent.
    pub fn weight(&self, row: &T) -> i64 {
        self.0.get(row).copied().unwrap_or(0)
    }

    /// The rows with nonzero weight, with their weights, in row order.
    pub fn iter(&self) -> impl Iterator<Item = (&T, i64)> {
        self.0.iter().map(|(t, w)| (t, *w))
    }

    /// Number of rows with nonzero weight.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether every weight is zero.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The rows that satisfy `keep`, with their weights: a restriction,
    /// which is linear.
    pub fn restrict(&self, keep: impl Fn(&T) -> bool) -> Self {
        ZSet(
            self.0
                .iter()
                .filter(|(t, _)| keep(t))
                .map(|(t, w)| (t.clone(), *w))
                .collect(),
        )
    }
}

impl<T: Ord + Clone + Debug> FromIterator<(T, i64)> for ZSet<T> {
    fn from_iter<I: IntoIterator<Item = (T, i64)>>(iter: I) -> Self {
        let mut z = Self::new();
        for (t, w) in iter {
            z.insert(t, w);
        }
        z
    }
}

impl<T: Ord + Clone + Debug> Group for ZSet<T> {
    fn add(&mut self, other: &Self) {
        for (t, w) in &other.0 {
            self.insert(t.clone(), *w);
        }
    }

    fn neg(&self) -> Self {
        ZSet(
            self.0
                .iter()
                .map(|(t, w)| (t.clone(), w.wrapping_neg()))
                .collect(),
        )
    }
}

/// The direct sum of two groups, added component by component.
impl<A: Group, B: Group> Group for (A, B) {
    fn add(&mut self, other: &Self) {
        self.0.add(&other.0);
        self.1.add(&other.1);
    }

    fn neg(&self) -> Self {
        (self.0.neg(), self.1.neg())
    }
}

/// A lattice whose elements hold rows: the bridge from the lattice of
/// state to the group of its changes.
///
/// [`rows`](Self::rows) is not a homomorphism: an overwrite raises a `map`
/// in its lattice and removes a row. The edge is therefore computed
/// against the integrated state, which it keeps.
pub trait Rows: Lattice {
    /// One row.
    type Row: Ord + Clone + Debug;

    /// The rows the state holds, each with weight +1.
    fn rows(&self) -> ZSet<Self::Row>;

    /// Joins `delta` into `self` and returns the net change of the rows:
    /// rows(self ⊔ delta) − rows(self). The default compares the rows
    /// before and after; the carriers here compute it from the parts that
    /// inflated alone.
    fn edge(&mut self, delta: &Self) -> ZSet<Self::Row> {
        let before = self.rows();
        if !self.join(delta) {
            return ZSet::new();
        }
        self.rows().minus(&before)
    }
}

impl<T: Ord + Clone + Debug> Rows for Set<T> {
    type Row = T;

    fn rows(&self) -> ZSet<T> {
        self.iter().map(|t| (t.clone(), 1)).collect()
    }

    fn edge(&mut self, delta: &Self) -> ZSet<T> {
        delta
            .iter()
            .filter(|t| self.insert((*t).clone()))
            .map(|t| (t.clone(), 1))
            .collect()
    }
}

impl<T: Ord + Clone + Debug> Rows for Max<T> {
    type Row = T;

    fn rows(&self) -> ZSet<T> {
        self.0.iter().map(|t| (t.clone(), 1)).collect()
    }

    fn edge(&mut self, delta: &Self) -> ZSet<T> {
        let before = self.0.clone();
        if !self.join(delta) {
            return ZSet::new();
        }
        let mut z = self.rows();
        if let Some(old) = before {
            z.insert(old, -1);
        }
        z
    }
}

impl<T: Ord + Clone + Debug> Rows for Min<T> {
    type Row = T;

    fn rows(&self) -> ZSet<T> {
        self.0.iter().map(|t| (t.clone(), 1)).collect()
    }

    fn edge(&mut self, delta: &Self) -> ZSet<T> {
        let before = self.0.clone();
        if !self.join(delta) {
            return ZSet::new();
        }
        let mut z = self.rows();
        if let Some(old) = before {
            z.insert(old, -1);
        }
        z
    }
}

impl<K: Ord + Clone + Debug, L: Rows> Rows for Pointwise<K, L> {
    type Row = (K, L::Row);

    fn rows(&self) -> ZSet<(K, L::Row)> {
        let mut z = ZSet::new();
        for (k, v) in self.iter() {
            for (r, w) in v.rows().iter() {
                z.insert((k.clone(), r.clone()), w);
            }
        }
        z
    }

    fn edge(&mut self, delta: &Self) -> ZSet<(K, L::Row)> {
        let mut z = ZSet::new();
        for (k, d) in delta.iter() {
            let mut v = self.get(k).cloned().unwrap_or_default();
            // Kept even when no row changed: a tombstone raises a `map`
            // without changing its rows, and must still absorb older
            // writes that arrive later.
            for (r, w) in v.edge(d).iter() {
                z.insert((k.clone(), r.clone()), w);
            }
            self.insert(k.clone(), v);
        }
        z
    }
}

/// The rows of a `map` are its present keys with their values; a
/// tombstone holds no row.
impl Rows for Map {
    type Row = (Vec<u8>, Vec<u8>);

    fn rows(&self) -> ZSet<(Vec<u8>, Vec<u8>)> {
        self.iter()
            .map(|(k, v)| ((k.to_vec(), v.to_vec()), 1))
            .collect()
    }

    fn edge(&mut self, delta: &Self) -> ZSet<(Vec<u8>, Vec<u8>)> {
        let mut z = ZSet::new();
        let before: Vec<(Vec<u8>, Option<Vec<u8>>)> = delta
            .entries()
            .map(|(k, _)| (k.to_vec(), self.get(k).map(<[u8]>::to_vec)))
            .collect();
        let changed = self.merge(&delta.to_delta());
        for (k, old) in before {
            if changed.get(&k).is_none() {
                continue;
            }
            if let Some(old) = old {
                z.insert((k.clone(), old), -1);
            }
            if let Some(new) = self.get(&k) {
                z.insert((k, new.to_vec()), 1);
            }
        }
        z
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::MapReplica;

    #[test]
    fn a_weight_that_reaches_zero_is_dropped() {
        let mut z = ZSet::of("a");
        z.insert("a", -1);
        assert!(z.is_empty());
        assert_eq!(z, ZSet::new());
    }

    #[test]
    fn the_edge_of_a_map_reports_inserts_overwrites_and_removals() {
        let mut w = MapReplica::new(1, 1);
        let mut x = Map::new();
        let step = |w: &MapReplica, x: &mut Map| -> ZSet<(Vec<u8>, Vec<u8>)> { x.edge(w.map()) };
        w.put(b"k".to_vec(), b"1".to_vec());
        assert_eq!(step(&w, &mut x), ZSet::of((b"k".to_vec(), b"1".to_vec())));
        assert!(step(&w, &mut x).is_empty());
        w.put(b"k".to_vec(), b"2".to_vec());
        let z = step(&w, &mut x);
        assert_eq!(z.weight(&(b"k".to_vec(), b"1".to_vec())), -1);
        assert_eq!(z.weight(&(b"k".to_vec(), b"2".to_vec())), 1);
        w.remove(b"k".to_vec());
        assert_eq!(
            step(&w, &mut x),
            ZSet::weighted((b"k".to_vec(), b"2".to_vec()), -1)
        );
    }
}
