//! Composition: queries one after the other, side by side, and their union.

use std::fmt::Debug;
use std::marker::PhantomData;

use super::{Carrier, Query};

/// `B ∘ A`: the query `A`, then the query `B` on its result. Its label is
/// `B`'s, and [`Label::then`](super::Label::then) must allow it: a monotone query after a
/// linear one is refused when the composite is compiled.
///
/// ```compile_fail
/// use noxerve_replication::lattice::Set;
/// use noxerve_replication::query::{Compose, Query, filter};
/// use noxerve_replication::zset::ZSet;
///
/// /// The rows of positive weight, as a set: a Z-set has no join, so this
/// /// is no monotone query of a Z-set.
/// struct Support;
///
/// impl Query<ZSet<u8>> for Support {
///     type Out = Set<u8>;
///     type Kept = ();
///     fn eval(&self, z: &ZSet<u8>) -> Set<u8> {
///         z.iter().filter(|(_, w)| *w > 0).map(|(t, _)| *t).collect()
///     }
///     fn step(&self, _: &mut (), z: &ZSet<u8>) -> Set<u8> {
///         self.eval(z)
///     }
/// }
///
/// let q = filter(|x: &u8| *x > 1).then(Support);
/// let _ = Query::<ZSet<u8>>::eval(&q, &ZSet::of(2));
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Then<A, B>(pub A, pub B);

/// Composes queries: `a.then(b)` is [`Then`]`(a, b)`.
pub trait Compose: Sized {
    /// This query, then `next` on its result.
    fn then<B>(self, next: B) -> Then<Self, B> {
        Then(self, next)
    }
}

impl<T> Compose for T {}

/// Refuses, when the composite is built, a composite that
/// [`Label::then`](super::Label::then) does not allow.
struct Composable<In, A, B>(Stages<In, A, B>);

type Stages<In, A, B> = PhantomData<fn(&In) -> (A, B)>;

impl<In, A: Query<In>, B: Query<A::Out>> Composable<In, A, B> {
    const CHECKED: () = assert!(
        <A::Out as Carrier>::LABEL
            .then(<B::Out as Carrier>::LABEL)
            .is_some(),
        "a monotone query cannot follow a linear one: a Z-set has no join"
    );
}

impl<In, A: Query<In>, B: Query<A::Out>> Query<In> for Then<A, B> {
    type Out = B::Out;
    type Kept = (A::Kept, B::Kept);
    const HOMOMORPHISM: bool = A::HOMOMORPHISM && B::HOMOMORPHISM;
    const SPLITS: bool = (A::SPLITS && B::HOMOMORPHISM) || (A::KEEPS_SPLITS && B::SPLITS);
    const KEEPS_SPLITS: bool = A::KEEPS_SPLITS && B::KEEPS_SPLITS;

    fn eval(&self, input: &In) -> B::Out {
        let () = Composable::<In, A, B>::CHECKED;
        self.1.eval(&self.0.eval(input))
    }

    fn step(&self, kept: &mut Self::Kept, change: &In) -> B::Out {
        let () = Composable::<In, A, B>::CHECKED;
        let mid = self.0.step(&mut kept.0, change);
        self.1.step(&mut kept.1, &mid)
    }
}

/// ⟨A, B⟩: both queries on one input, their results paired. The pairing
/// is the product in the category of lattices and the direct sum in the
/// category of abelian groups, so it is an operator when both are.
#[derive(Clone, Copy, Debug)]
pub struct Both<A, B>(pub A, pub B);

/// Pairs two queries on one input: [`Both`].
pub fn both<A, B>(a: A, b: B) -> Both<A, B> {
    Both(a, b)
}

impl<In, A: Query<In>, B: Query<In>> Query<In> for Both<A, B> {
    type Out = (A::Out, B::Out);
    type Kept = (A::Kept, B::Kept);
    const HOMOMORPHISM: bool = A::HOMOMORPHISM && B::HOMOMORPHISM;
    const SPLITS: bool = A::SPLITS && B::SPLITS;
    const KEEPS_SPLITS: bool = A::KEEPS_SPLITS && B::KEEPS_SPLITS;

    fn eval(&self, input: &In) -> Self::Out {
        (self.0.eval(input), self.1.eval(input))
    }

    fn step(&self, kept: &mut Self::Kept, change: &In) -> Self::Out {
        (
            self.0.step(&mut kept.0, change),
            self.1.step(&mut kept.1, change),
        )
    }
}

/// The combination of the two sides of a pair: their join, or their sum.
/// The join is a morphism from the product L × L to L, and the sum one
/// from the direct sum G ⊕ G to G.
#[derive(Clone, Copy, Debug)]
pub struct Union;

/// Combines the two sides of a pair: [`Union`].
pub fn union() -> Union {
    Union
}

impl<C: Carrier> Query<(C, C)> for Union {
    type Out = C;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &(C, C)) -> C {
        let mut c = input.0.clone();
        c.plus(&input.1);
        c
    }

    fn step(&self, _: &mut (), change: &(C, C)) -> C {
        self.eval(change)
    }
}
