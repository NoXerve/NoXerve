//! Operators on rows: sets (monotone) and Z-sets (linear).

use std::fmt::Debug;

use super::{Carrier, Query};
use crate::lattice::{Lattice, Pointwise, Set};
use crate::zset::ZSet;

/// Keeps the rows that satisfy a predicate: a restriction to a subobject.
///
/// - On a [`Set`] it keeps the elements that satisfy it: monotone.
/// - On a [`ZSet`] it keeps the rows that satisfy it, with their weights:
///   linear.
/// - On a [`Map`](crate::map::Map), whose rows are its present `(key, value)` pairs, an
///   entry whose row fails becomes a tombstone with the same premise and
///   tag: monotone, because they still order it against every other write
///   of its key. Its rows are the rows of the map that satisfy the
///   predicate.
#[derive(Clone, Copy, Debug)]
pub struct Filter<F>(pub F);

/// Keeps the rows that satisfy `predicate`: [`Filter`].
pub fn filter<F>(predicate: F) -> Filter<F> {
    Filter(predicate)
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> bool> Query<Set<T>> for Filter<F> {
    type Out = Set<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Set<T>) -> Set<T> {
        input.restrict(&self.0)
    }

    fn step(&self, _: &mut (), change: &Set<T>) -> Set<T> {
        self.eval(change)
    }
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> bool> Query<ZSet<T>> for Filter<F> {
    type Out = ZSet<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &ZSet<T>) -> ZSet<T> {
        input.restrict(&self.0)
    }

    fn step(&self, _: &mut (), change: &ZSet<T>) -> ZSet<T> {
        self.eval(change)
    }
}

/// The image of the rows under a function f: the functor applied to f.
///
/// - On a [`Set`], the direct image {f(a) | a ∈ x}: rows that meet are
///   one row. Monotone.
/// - On a [`ZSet`], the pushforward: the weight of b is the sum of the
///   weights of the rows a with f(a) = b. Linear; a count by group is the
///   image under the group's key.
#[derive(Clone, Copy, Debug)]
pub struct Image<F>(pub F);

/// The image of the rows under `f`: [`Image`].
pub fn image<F>(f: F) -> Image<F> {
    Image(f)
}

impl<A, B, F> Query<Set<A>> for Image<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    F: Fn(&A) -> B,
{
    type Out = Set<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Set<B> {
        input.iter().map(&self.0).collect()
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Set<B> {
        self.eval(change)
    }
}

impl<A, B, F> Query<ZSet<A>> for Image<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    F: Fn(&A) -> B,
{
    type Out = ZSet<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &ZSet<A>) -> ZSet<B> {
        input.iter().map(|(a, w)| ((self.0)(a), w)).collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<A>) -> ZSet<B> {
        self.eval(change)
    }
}

/// The image of the rows under a function to finite lists, flattened: a
/// row may give no rows or many. On a [`Set`], monotone; on a [`ZSet`],
/// linear, each row given once per occurrence with the weight of the row
/// it came from.
#[derive(Clone, Copy, Debug)]
pub struct FlatImage<F>(pub F);

/// The flattened image of the rows under `f`: [`FlatImage`].
pub fn flat_image<F>(f: F) -> FlatImage<F> {
    FlatImage(f)
}

impl<A, B, I, F> Query<Set<A>> for FlatImage<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    I: IntoIterator<Item = B>,
    F: Fn(&A) -> I,
{
    type Out = Set<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Set<B> {
        input.iter().flat_map(&self.0).collect()
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Set<B> {
        self.eval(change)
    }
}

impl<A, B, I, F> Query<ZSet<A>> for FlatImage<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    I: IntoIterator<Item = B>,
    F: Fn(&A) -> I,
{
    type Out = ZSet<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &ZSet<A>) -> ZSet<B> {
        input
            .iter()
            .flat_map(|(a, w)| (self.0)(a).into_iter().map(move |b| (b, w)))
            .collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<A>) -> ZSet<B> {
        self.eval(change)
    }
}

/// The fold of a set into a lattice: ⊔ₐ f(a), the unique join-preserving
/// extension of f: A → L to `Set<A>`, since a set is the free
/// join-semilattice on its elements. Monotone, whatever f is: a maximum,
/// a minimum or a union of the rows.
#[derive(Clone, Copy, Debug)]
pub struct Fold<F>(pub F);

/// Folds a set into a lattice by `f`: [`Fold`].
pub fn fold<F>(f: F) -> Fold<F> {
    Fold(f)
}

impl<A, L, F> Query<Set<A>> for Fold<F>
where
    A: Ord + Clone + Debug,
    L: Lattice + Carrier,
    F: Fn(&A) -> L,
{
    type Out = L;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> L {
        let mut out = L::default();
        for a in input.iter() {
            Lattice::join(&mut out, &(self.0)(a));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> L {
        self.eval(change)
    }
}

/// Groups a set's rows by a key and folds each group into a lattice:
/// a ↦ {key(a) ↦ value(a)}, joined. Monotone, as [`Fold`] into
/// [`Pointwise`]. A maximum per group is `group_by(key, |a| Max::of(..))`.
#[derive(Clone, Copy, Debug)]
pub struct GroupBy<K, V> {
    /// The group of a row.
    pub key: K,
    /// What a row adds to its group.
    pub value: V,
}

/// Groups rows by `key` and folds each group by `value`: [`GroupBy`].
pub fn group_by<K, V>(key: K, value: V) -> GroupBy<K, V> {
    GroupBy { key, value }
}

impl<A, G, L, K, V> Query<Set<A>> for GroupBy<K, V>
where
    A: Ord + Clone + Debug,
    G: Ord + Clone + Debug,
    L: Lattice,
    K: Fn(&A) -> G,
    V: Fn(&A) -> L,
{
    type Out = Pointwise<G, L>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Pointwise<G, L> {
        let mut out = Pointwise::new();
        for a in input.iter() {
            out.insert((self.key)(a), (self.value)(a));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Pointwise<G, L> {
        self.eval(change)
    }
}

/// Multiplies the weight of each row of a Z-set by an integer of the row:
/// linear. A sum by group is `weigh(value).then(image(key))`: the weight of
/// a group is the sum of the values of its rows, counted with their
/// weights.
#[derive(Clone, Copy, Debug)]
pub struct Weigh<F>(pub F);

/// Multiplies each row's weight by `f(row)`: [`Weigh`].
pub fn weigh<F>(f: F) -> Weigh<F> {
    Weigh(f)
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> i64> Query<ZSet<T>> for Weigh<F> {
    type Out = ZSet<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &ZSet<T>) -> ZSet<T> {
        input
            .iter()
            .map(|(t, w)| (t.clone(), w.wrapping_mul((self.0)(t))))
            .collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<T>) -> ZSet<T> {
        self.eval(change)
    }
}
