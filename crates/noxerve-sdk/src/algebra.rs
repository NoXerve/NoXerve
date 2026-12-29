//! Combiners and the laws they obey.
//!
//! A combiner is a type with a [`Combine::combine`] operation. What the
//! runtime library may do with a combination of parts depends on the
//! combiner's laws:
//!
//! | Law | Means | Licenses |
//! |---|---|---|
//! | [`Associative`] | `(a ⊕ b) ⊕ c == a ⊕ (b ⊕ c)` | splitting the parts anywhere, combining in a tree |
//! | [`Identity`] | `e ⊕ a == a == a ⊕ e` | empty parts, combining nothing |
//! | [`Commutative`] | `a ⊕ b == b ⊕ a` | combining parts in the order they arrive |
//! | [`Idempotent`] | `a ⊕ a == a` | parts that arrive more than once |
//!
//! They compose into [`Monoid`] (associative with an identity),
//! [`CommutativeMonoid`] and [`Lattice`] (a commutative, idempotent
//! monoid: a join-semilattice with a least element).
//!
//! The laws hold by construction for the combiners here ([`Max`], [`Min`],
//! [`Sum`], [`SetUnion`], [`MapUnion`]) and for tuples of them. A combiner
//! of your own declares its laws with
//! [`#[noxerve::laws(...)]`](crate::laws), which also generates a test of
//! each declared law; the law traits cannot be implemented without it.
//!
//! ```ignore
//! #[derive(Clone, Debug, Default, PartialEq)]
//! #[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
//! struct Mean { sum: i64, count: u64 } // a monoid; the mean itself is not
//!
//! impl noxerve::algebra::Combine for Mean {
//!     fn combine(self, other: Self) -> Self {
//!         Mean { sum: self.sum + other.sum, count: self.count + other.count }
//!     }
//! }
//!
//! fn means() -> Vec<Mean> {
//!     vec![Mean::default(), Mean { sum: 3, count: 1 }, Mean { sum: -7, count: 4 }]
//! }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use crate::__private::Declared;

/// A binary operation on a type. Implementing it claims no law; the law
/// traits below do.
pub trait Combine: Sized {
    /// Combines two values into one.
    fn combine(self, other: Self) -> Self;
}

/// `(a ⊕ b) ⊕ c == a ⊕ (b ⊕ c)`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared associative",
    label = "combining parts in any grouping needs an associative combiner",
    note = "declare the laws with `#[noxerve::laws(associative, ..., tested_by = ...)]`, or build the type from `Max`, `Min`, `Sum`, `SetUnion` and `MapUnion`"
)]
pub trait Associative: Combine + Declared {}

/// `e ⊕ a == a == a ⊕ e` for [`Identity::identity`] `e`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no declared identity",
    label = "combining any number of parts, none included, needs an identity",
    note = "declare it with `#[noxerve::laws(identity = <expression>, ..., tested_by = ...)]`"
)]
pub trait Identity: Combine + Declared {
    /// The neutral value: combining it with any value gives that value.
    fn identity() -> Self;
}

/// `a ⊕ b == b ⊕ a`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared commutative",
    label = "parts that arrive in any order need a commutative combiner",
    note = "declare `commutative` in `#[noxerve::laws(...)]` only if `a.combine(b) == b.combine(a)`; otherwise combine parts that have an order the same in every run, such as `in_order()` on the calls of several keys, which needs only a `Monoid`"
)]
pub trait Commutative: Combine + Declared {}

/// `a ⊕ a == a`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared idempotent",
    label = "parts that may arrive more than once need an idempotent combiner",
    note = "declare `idempotent` in `#[noxerve::laws(...)]` only if `a.combine(a) == a`"
)]
pub trait Idempotent: Combine + Declared {}

/// An associative combiner with an identity. Implemented for every type
/// that is [`Associative`] and has an [`Identity`].
pub trait Monoid: Associative + Identity {}
impl<T: Associative + Identity> Monoid for T {}

/// A [`Monoid`] that is also [`Commutative`]: parts may be combined in any
/// order.
pub trait CommutativeMonoid: Monoid + Commutative {}
impl<T: Monoid + Commutative> CommutativeMonoid for T {}

/// A [`CommutativeMonoid`] that is also [`Idempotent`]: a join-semilattice
/// with a least element. Parts may be combined in any order, any grouping
/// and any number of times.
pub trait Lattice: CommutativeMonoid + Idempotent {}
impl<T: CommutativeMonoid + Idempotent> Lattice for T {}

/// The larger value; the identity is "no value".
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Max<T>(pub Option<T>);

/// The smaller value; the identity is "no value".
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Min<T>(pub Option<T>);

impl<T> Max<T> {
    /// The combiner holding `value`.
    pub fn of(value: T) -> Self {
        Max(Some(value))
    }
}

impl<T> Min<T> {
    /// The combiner holding `value`.
    pub fn of(value: T) -> Self {
        Min(Some(value))
    }
}

impl<T: Ord> Combine for Max<T> {
    fn combine(self, other: Self) -> Self {
        Max(self.0.max(other.0))
    }
}

impl<T: Ord> Combine for Min<T> {
    fn combine(self, other: Self) -> Self {
        Min(match (self.0, other.0) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }
}

/// The sum of integers, wrapping on overflow, which keeps it associative.
/// There is no `Sum` of floating-point numbers: their addition is not
/// associative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sum<T>(pub T);

/// The integers [`Sum`] adds.
#[diagnostic::on_unimplemented(
    message = "no `Sum` of `{Self}`: `Sum` adds integers, and addition of floats is not associative",
    label = "not an integer",
    note = "add floats with `.in_order().all::<FloatSum>()`, in the order of the items, so that every run gives the same bits"
)]
pub trait Integer: Copy + Default + private::Integer {}

mod private {
    pub trait Integer {
        fn wrapping(self, other: Self) -> Self;
    }
}

macro_rules! integers {
    ($($t:ty)*) => {$(
        impl private::Integer for $t {
            fn wrapping(self, other: Self) -> Self {
                self.wrapping_add(other)
            }
        }
        impl Integer for $t {}
    )*};
}
integers!(i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize);

impl<T: Integer> From<T> for Sum<T> {
    fn from(value: T) -> Self {
        Sum(value)
    }
}

impl<T> From<T> for Max<T> {
    fn from(value: T) -> Self {
        Max(Some(value))
    }
}

impl<T> From<T> for Min<T> {
    fn from(value: T) -> Self {
        Min(Some(value))
    }
}

impl<T: Integer> Combine for Sum<T> {
    fn combine(self, other: Self) -> Self {
        Sum(private::Integer::wrapping(self.0, other.0))
    }
}

/// The union of sets.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SetUnion<T>(pub BTreeSet<T>);

impl<T: Ord> SetUnion<T> {
    /// The set of one value.
    pub fn of(value: T) -> Self {
        SetUnion(BTreeSet::from([value]))
    }
}

impl<T: Ord> From<T> for SetUnion<T> {
    fn from(value: T) -> Self {
        SetUnion::of(value)
    }
}

impl<T: Ord> Combine for SetUnion<T> {
    fn combine(mut self, mut other: Self) -> Self {
        if self.0.len() < other.0.len() {
            std::mem::swap(&mut self, &mut other);
        }
        self.0.extend(other.0);
        self
    }
}

/// The union of maps, combining the values of keys present in both.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MapUnion<K, V>(pub BTreeMap<K, V>);

impl<K: Ord, V> MapUnion<K, V> {
    /// The map of one entry.
    pub fn of(key: K, value: V) -> Self {
        MapUnion(BTreeMap::from([(key, value)]))
    }
}

impl<K: Ord, V> From<(K, V)> for MapUnion<K, V> {
    fn from((key, value): (K, V)) -> Self {
        MapUnion::of(key, value)
    }
}

impl<K: Ord, V: Combine> Combine for MapUnion<K, V> {
    fn combine(mut self, other: Self) -> Self {
        for (k, v) in other.0 {
            let merged = match self.0.remove(&k) {
                Some(mine) => mine.combine(v),
                None => v,
            };
            self.0.insert(k, merged);
        }
        self
    }
}

// The laws of the combinators above, by construction.
impl<T: Ord> Declared for Max<T> {}
impl<T: Ord> Associative for Max<T> {}
impl<T: Ord> Commutative for Max<T> {}
impl<T: Ord> Idempotent for Max<T> {}
impl<T: Ord> Identity for Max<T> {
    fn identity() -> Self {
        Max(None)
    }
}

impl<T: Ord> Declared for Min<T> {}
impl<T: Ord> Associative for Min<T> {}
impl<T: Ord> Commutative for Min<T> {}
impl<T: Ord> Idempotent for Min<T> {}
impl<T: Ord> Identity for Min<T> {
    fn identity() -> Self {
        Min(None)
    }
}

impl<T: Integer> Declared for Sum<T> {}
impl<T: Integer> Associative for Sum<T> {}
impl<T: Integer> Commutative for Sum<T> {}
impl<T: Integer> Identity for Sum<T> {
    fn identity() -> Self {
        Sum(T::default())
    }
}

impl<T: Ord> Declared for SetUnion<T> {}
impl<T: Ord> Associative for SetUnion<T> {}
impl<T: Ord> Commutative for SetUnion<T> {}
impl<T: Ord> Idempotent for SetUnion<T> {}
impl<T: Ord> Identity for SetUnion<T> {
    fn identity() -> Self {
        SetUnion(BTreeSet::new())
    }
}

// A map union has the laws of its values' combiner.
impl<K: Ord, V: Combine + Declared> Declared for MapUnion<K, V> {}
impl<K: Ord, V: Associative> Associative for MapUnion<K, V> {}
impl<K: Ord, V: Commutative> Commutative for MapUnion<K, V> {}
impl<K: Ord, V: Idempotent> Idempotent for MapUnion<K, V> {}
impl<K: Ord, V: Combine + Declared> Identity for MapUnion<K, V> {
    fn identity() -> Self {
        MapUnion(BTreeMap::new())
    }
}

// A tuple combines component by component, and has the laws its
// components share.
macro_rules! tuples {
    ($(($($t:ident $i:tt),+))*) => {$(
        impl<$($t: Combine),+> Combine for ($($t,)+) {
            fn combine(self, other: Self) -> Self {
                ($(self.$i.combine(other.$i),)+)
            }
        }
        impl<$($t: Combine + Declared),+> Declared for ($($t,)+) {}
        impl<$($t: Associative),+> Associative for ($($t,)+) {}
        impl<$($t: Commutative),+> Commutative for ($($t,)+) {}
        impl<$($t: Idempotent),+> Idempotent for ($($t,)+) {}
        impl<$($t: Identity),+> Identity for ($($t,)+) {
            fn identity() -> Self {
                ($($t::identity(),)+)
            }
        }
    )*};
}
tuples! {
    (A 0, B 1)
    (A 0, B 1, C 2)
    (A 0, B 1, C 2, D 3)
}

/// The checks that [`#[noxerve::laws(...)]`](crate::laws) generates: each
/// tries a law on every pair or triple of sample values and panics with a
/// counterexample. A sample set should include the identity and values on
/// both sides of any edge the combiner has.
pub mod check {
    use super::{Combine, Debug, Identity};

    fn c<T: Combine + Clone>(a: &T, b: &T) -> T {
        a.clone().combine(b.clone())
    }

    /// `(a ⊕ b) ⊕ c == a ⊕ (b ⊕ c)` on every triple.
    pub fn associative<T: Combine + Clone + PartialEq + Debug>(samples: &[T]) {
        for a in samples {
            for b in samples {
                for x in samples {
                    let left = c(&c(a, b), x);
                    let right = c(a, &c(b, x));
                    assert!(
                        left == right,
                        "not associative: (a ⊕ b) ⊕ c = {left:?}, a ⊕ (b ⊕ c) = {right:?} \
                         for a = {a:?}, b = {b:?}, c = {x:?}"
                    );
                }
            }
        }
    }

    /// `a ⊕ b == b ⊕ a` on every pair.
    pub fn commutative<T: Combine + Clone + PartialEq + Debug>(samples: &[T]) {
        for a in samples {
            for b in samples {
                let (ab, ba) = (c(a, b), c(b, a));
                assert!(
                    ab == ba,
                    "not commutative: a ⊕ b = {ab:?}, b ⊕ a = {ba:?} for a = {a:?}, b = {b:?}"
                );
            }
        }
    }

    /// `a ⊕ a == a` on every sample.
    pub fn idempotent<T: Combine + Clone + PartialEq + Debug>(samples: &[T]) {
        for a in samples {
            let aa = c(a, a);
            assert!(aa == *a, "not idempotent: a ⊕ a = {aa:?} for a = {a:?}");
        }
    }

    /// `e ⊕ a == a == a ⊕ e` on every sample.
    pub fn identity<T: Identity + Clone + PartialEq + Debug>(samples: &[T]) {
        let e = T::identity();
        for a in samples {
            let (ea, ae) = (c(&e, a), c(a, &e));
            assert!(
                ea == *a && ae == *a,
                "not an identity: e = {e:?}, e ⊕ a = {ea:?}, a ⊕ e = {ae:?} for a = {a:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lattice<T: Lattice + Clone + PartialEq + Debug>(samples: &[T]) {
        check::associative(samples);
        check::commutative(samples);
        check::idempotent(samples);
        check::identity(samples);
    }

    #[test]
    fn combinators_obey_their_laws() {
        lattice(&[Max(None), Max::of(3), Max::of(-1), Max::of(3)]);
        lattice(&[Min(None), Min::of(3), Min::of(-1)]);
        lattice(&[SetUnion::identity(), SetUnion::of(1), SetUnion::of(2)]);
        lattice(&[
            MapUnion::identity(),
            MapUnion::of("a", Max::of(1)),
            MapUnion::of("a", Max::of(2)),
            MapUnion::of("b", Max::of(0)),
        ]);
        lattice(&[
            (Max::of(1), SetUnion::of('x')),
            (Max(None), SetUnion::of('y')),
            Identity::identity(),
        ]);

        let sums = [Sum(0i64), Sum(5), Sum(-9), Sum(i64::MAX), Sum(i64::MIN)];
        check::associative(&sums);
        check::commutative(&sums);
        check::identity(&sums);
    }

    /// Declared with the attribute, which generates the test
    /// `__noxerve_laws_of_Mean` of each law it names.
    #[derive(Clone, Debug, Default, PartialEq)]
    #[crate::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
    struct Mean {
        sum: i64,
        count: u64,
    }

    impl Combine for Mean {
        fn combine(self, other: Self) -> Self {
            Mean {
                sum: self.sum + other.sum,
                count: self.count + other.count,
            }
        }
    }

    fn means() -> Vec<Mean> {
        vec![
            Mean::default(),
            Mean { sum: 3, count: 1 },
            Mean { sum: -7, count: 4 },
        ]
    }

    #[test]
    fn a_declared_combiner_reduces() {
        let total = crate::Gather::unordered(means()).reduce();
        assert_eq!(total, Mean { sum: -4, count: 5 });
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Concat(String);
    impl Combine for Concat {
        fn combine(self, other: Self) -> Self {
            Concat(self.0 + &other.0)
        }
    }

    #[test]
    #[should_panic(expected = "not commutative")]
    fn the_checks_catch_a_false_law() {
        check::commutative(&[Concat("a".into()), Concat("b".into())]);
    }
}
