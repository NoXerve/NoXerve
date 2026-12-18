//! The edge, from monotone to linear, and the join of two relations.

use std::collections::BTreeMap;
use std::fmt::Debug;

use super::Query;
use crate::lattice::{Lattice, Pointwise, Set};
use crate::zset::{Group, Rows, ZSet};

/// The rows of a lattice, as a Z-set: rows(x). Its changes are computed
/// by [`Rows::edge`] against the integrated input, which it keeps, so a
/// lattice delta delivered twice yields the zero change. Linear: its
/// result is a Z-set. It is not a homomorphism, since an overwrite raises
/// a `map` and removes a row; it is where a linear query starts on
/// replicated state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edge;

/// The rows of a lattice, as a Z-set: [`Edge`].
pub fn edge() -> Edge {
    Edge
}

impl<L: Rows> Query<L> for Edge {
    type Out = ZSet<L::Row>;
    type Kept = L;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &L) -> ZSet<L::Row> {
        input.rows()
    }

    fn step(&self, kept: &mut L, change: &L) -> ZSet<L::Row> {
        kept.edge(change)
    }
}

/// The equi-join of two relations on their first column: (k, a) and
/// (k, b) give (k, a, b).
///
/// - On a pair of [`Set`]s, a bimorphism: it commutes with joins in each
///   argument, (a ⊔ a′) ⋈ b = (a ⋈ b) ⊔ (a′ ⋈ b), and likewise on the
///   right. Monotone.
/// - On a pair of [`ZSet`]s, bilinear: it distributes over sums in each
///   argument, and the weight of (k, a, b) is the product of the weights.
///   Linear.
///
/// Not a homomorphism of the pair: it keeps both integrated inputs, and a
/// change (δa, δb) of the pair changes the result by
/// δa ⋈ b + a ⋈ δb + δa ⋈ δb, with a and b the inputs before the change.
#[derive(Clone, Copy, Debug, Default)]
pub struct Join;

/// The equi-join of two relations on their first column: [`Join`].
pub fn join() -> Join {
    Join
}

/// The rows of a relation, indexed by their first column.
type SetIndex<K, A> = Pointwise<K, Set<A>>;

fn set_index<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(rel: &Set<(K, A)>) -> SetIndex<K, A> {
    let mut idx = Pointwise::new();
    for (k, a) in rel.iter() {
        idx.insert(k.clone(), Set::of(a.clone()));
    }
    idx
}

fn set_join<K, A, B>(left: &SetIndex<K, A>, right: &SetIndex<K, B>) -> Set<(K, A, B)>
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    let mut out = Set::new();
    for (k, l) in left.iter() {
        if let Some(r) = right.get(k) {
            for a in l.iter() {
                for b in r.iter() {
                    out.insert((k.clone(), a.clone(), b.clone()));
                }
            }
        }
    }
    out
}

impl<K, A, B> Query<(Set<(K, A)>, Set<(K, B)>)> for Join
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    type Out = Set<(K, A, B)>;
    type Kept = (SetIndex<K, A>, SetIndex<K, B>);
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &(Set<(K, A)>, Set<(K, B)>)) -> Set<(K, A, B)> {
        set_join(&set_index(&input.0), &set_index(&input.1))
    }

    fn step(&self, kept: &mut Self::Kept, change: &(Set<(K, A)>, Set<(K, B)>)) -> Set<(K, A, B)> {
        let da = set_index(&change.0);
        let db = set_index(&change.1);
        // δa ⋈ (b ⊔ δb), then a ⋈ δb: together δa ⋈ b ⊔ a ⋈ δb ⊔ δa ⋈ δb.
        kept.1.join(&db);
        let mut out = set_join(&da, &kept.1);
        out.join(&set_join(&kept.0, &db));
        kept.0.join(&da);
        out
    }
}

/// The rows of a weighted relation, indexed by their first column.
type ZIndex<K, A> = BTreeMap<K, ZSet<A>>;

fn z_index<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(rel: &ZSet<(K, A)>) -> ZIndex<K, A> {
    let mut idx: ZIndex<K, A> = BTreeMap::new();
    for ((k, a), w) in rel.iter() {
        idx.entry(k.clone()).or_default().insert(a.clone(), w);
    }
    idx
}

fn z_add<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(
    idx: &mut ZIndex<K, A>,
    change: &ZIndex<K, A>,
) {
    for (k, z) in change {
        let slot = idx.entry(k.clone()).or_default();
        slot.add(z);
        if slot.is_empty() {
            idx.remove(k);
        }
    }
}

fn z_join<K, A, B>(left: &ZIndex<K, A>, right: &ZIndex<K, B>) -> ZSet<(K, A, B)>
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    let mut out = ZSet::new();
    for (k, l) in left {
        if let Some(r) = right.get(k) {
            for (a, wa) in l.iter() {
                for (b, wb) in r.iter() {
                    out.insert((k.clone(), a.clone(), b.clone()), wa.wrapping_mul(wb));
                }
            }
        }
    }
    out
}

impl<K, A, B> Query<(ZSet<(K, A)>, ZSet<(K, B)>)> for Join
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    type Out = ZSet<(K, A, B)>;
    type Kept = (ZIndex<K, A>, ZIndex<K, B>);
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &(ZSet<(K, A)>, ZSet<(K, B)>)) -> ZSet<(K, A, B)> {
        z_join(&z_index(&input.0), &z_index(&input.1))
    }

    fn step(
        &self,
        kept: &mut Self::Kept,
        change: &(ZSet<(K, A)>, ZSet<(K, B)>),
    ) -> ZSet<(K, A, B)> {
        let da = z_index(&change.0);
        let db = z_index(&change.1);
        // δa ⋈ b, then (a + δa) ⋈ δb: together δa ⋈ b + a ⋈ δb + δa ⋈ δb.
        let mut out = z_join(&da, &kept.1);
        z_add(&mut kept.0, &da);
        out.add(&z_join(&kept.0, &db));
        z_add(&mut kept.1, &db);
        out
    }
}
