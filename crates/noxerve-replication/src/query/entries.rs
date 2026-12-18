//! Operators on the state kind `map`.
//!
//! A map's parts are entries {key ↦ (premise, tag, value or tombstone)},
//! ordered per key by premise, then tag. A function of its entries is
//! join-preserving exactly when it keeps each entry's premise and tag: then
//! the newer write of a key still wins in the result. These operators keep
//! both. They assume one write per tag, which the tag order guarantees (R3).

use std::collections::BTreeMap;
use std::fmt::Debug;

use super::Query;
use super::rows::Filter;
use crate::lattice::Pointwise;
use crate::map::{Delta, Entry, Map};

impl<F: Fn(&(Vec<u8>, Vec<u8>)) -> bool> Query<Map> for Filter<F> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            let keep = e
                .value
                .as_ref()
                .is_some_and(|v| (self.0)(&(k.to_vec(), v.clone())));
            let entry = if keep {
                e.clone()
            } else {
                Entry {
                    tag: e.tag,
                    value: None,
                }
            };
            d.insert_with(k.to_vec(), c, entry);
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// Moves each entry to a new key, h(key), keeping its premise, tag and
/// value: keys that meet keep the largest entry. Monotone.
#[derive(Clone, Copy, Debug)]
pub struct Rekey<H>(pub H);

/// Moves each entry of a map to the key `h(key)`: [`Rekey`].
pub fn rekey<H>(h: H) -> Rekey<H> {
    Rekey(h)
}

impl<H: Fn(&[u8]) -> Vec<u8>> Query<Map> for Rekey<H> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            d.insert_with((self.0)(k), c, e.clone());
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// Replaces each present value by g(key, value), keeping premises, tags
/// and tombstones. Monotone.
#[derive(Clone, Copy, Debug)]
pub struct Revalue<G>(pub G);

/// Replaces each value of a map by `g(key, value)`: [`Revalue`].
pub fn revalue<G>(g: G) -> Revalue<G> {
    Revalue(g)
}

impl<G: Fn(&[u8], &[u8]) -> Vec<u8>> Query<Map> for Revalue<G> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            let entry = Entry {
                tag: e.tag,
                value: e.value.as_ref().map(|v| (self.0)(k, v)),
            };
            d.insert_with(k.to_vec(), c, entry);
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// Groups a map's entries by a function of their keys, h(key): a map per
/// group, the entries keeping their keys, premises and tags. Monotone. A group that
/// depends on the value is not monotone on a map, since an overwrite can
/// move a key out of its group; it is computed on rows, after the
/// [`edge`](super::edge), with [`image`](super::image).
#[derive(Clone, Copy, Debug)]
pub struct Nest<H>(pub H);

/// Groups a map's entries by `h(key)`: [`Nest`].
pub fn nest<H>(h: H) -> Nest<H> {
    Nest(h)
}

impl<G: Ord + Clone + Debug, H: Fn(&[u8]) -> G> Query<Map> for Nest<H> {
    type Out = Pointwise<G, Map>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Pointwise<G, Map> {
        let mut groups: BTreeMap<G, Delta> = BTreeMap::new();
        for (k, c, e) in input.with_premises() {
            groups
                .entry((self.0)(k))
                .or_default()
                .insert_with(k.to_vec(), c, e.clone());
        }
        let mut out = Pointwise::new();
        for (g, d) in groups {
            out.insert(g, Map::from(d));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Map) -> Pointwise<G, Map> {
        self.eval(change)
    }
}
