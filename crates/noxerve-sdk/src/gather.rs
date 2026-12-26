//! The answers of several calls, and what may be done with them.
//!
//! A [`Gather`] holds the parts that came back and the failures. Its second
//! type parameter says whether the parts have an order: the replies of a
//! broadcast are [`Unordered`], because they arrive in any order. Reducing unordered parts therefore needs a
//! combiner whose result does not depend on the order, a
//! [`CommutativeMonoid`](crate::algebra::CommutativeMonoid);
//! [`Gather::ordered`] puts the parts in the order the calls were made, and
//! then a [`Monoid`](crate::algebra::Monoid) is enough. A plain closure is
//! not a combiner: it states no laws.
//!
//! ```ignore
//! let hits: Sum<u64> = functions::index::COUNT
//!     .broadcast(args)
//!     .await
//!     .at_least(2)?
//!     .try_map(|p| match p.decode()? {
//!         Value::Int(n) => Ok(Sum(n as u64)),
//!         other => Err(Error::Invalid(format!("not a count: {other:?}"))),
//!     })
//!     .reduce(); // Sum<u64> is a commutative monoid
//! ```

use std::marker::PhantomData;

use crate::Error;
use crate::algebra::{CommutativeMonoid, Monoid};

/// Parts that arrive in any order.
#[derive(Clone, Copy, Debug)]
pub struct Unordered;

/// Parts in the order their calls were made.
#[derive(Clone, Copy, Debug)]
pub struct Ordered;

/// What a reduction over parts in order `O` needs of the parts' type:
/// a [`CommutativeMonoid`] for [`Unordered`] parts, a [`Monoid`] for
/// [`Ordered`] ones.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot reduce parts in order `{O}`",
    label = "unordered parts need a `CommutativeMonoid`; ordered parts need a `Monoid`",
    note = "declare the combiner's laws with `#[noxerve::laws(...)]`, or build it from `Max`, `Min`, `Sum`, `SetUnion` and `MapUnion`"
)]
pub trait Reduce<O>: Monoid {}

impl<T: CommutativeMonoid> Reduce<Unordered> for T {}
impl<T: Monoid> Reduce<Ordered> for T {}

/// The answers of several calls: the parts that came back, each with the
/// rank of its call, and the failures.
#[derive(Debug)]
#[must_use]
pub struct Gather<T, O = Unordered> {
    parts: Vec<(usize, T)>,
    failures: Vec<Error>,
    order: PhantomData<O>,
}

impl<T> Gather<T, Unordered> {
    /// Values taken as parts that may arrive in any order.
    pub fn unordered(parts: impl IntoIterator<Item = T>) -> Self {
        Gather {
            parts: parts.into_iter().enumerate().collect(),
            failures: Vec::new(),
            order: PhantomData,
        }
    }

    /// The answers of calls, in the order the calls were made.
    pub(crate) fn from_results(results: impl IntoIterator<Item = Result<T, Error>>) -> Self {
        let mut gather = Gather::unordered([]);
        for (rank, result) in results.into_iter().enumerate() {
            match result {
                Ok(part) => gather.parts.push((rank, part)),
                Err(e) => gather.failures.push(e),
            }
        }
        gather
    }

    /// The parts in the order their calls were made.
    pub fn ordered(mut self) -> Gather<T, Ordered> {
        self.parts.sort_by_key(|(rank, _)| *rank);
        Gather {
            parts: self.parts,
            failures: self.failures,
            order: PhantomData,
        }
    }
}

impl<T> Gather<T, Ordered> {
    /// The parts, in order.
    pub fn into_vec(self) -> Vec<T> {
        self.parts.into_iter().map(|(_, part)| part).collect()
    }
}

impl<T, O> Gather<T, O> {
    /// How many parts came back.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    /// Whether no part came back.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The failures.
    pub fn failures(&self) -> &[Error] {
        &self.failures
    }

    /// The gather, if every call answered.
    pub fn all(self) -> Result<Self, Error> {
        let calls = self.parts.len() + self.failures.len();
        self.at_least(calls)
    }

    /// The gather, if at least `k` calls answered; otherwise the first
    /// failure, or `unavailable` if there was none.
    pub fn at_least(mut self, k: usize) -> Result<Self, Error> {
        if self.parts.len() >= k {
            Ok(self)
        } else if self.failures.is_empty() {
            Err(Error::Unavailable(format!(
                "{} of the {k} parts asked for came back",
                self.parts.len()
            )))
        } else {
            Err(self.failures.swap_remove(0))
        }
    }

    /// The first part that came back.
    pub fn first(self) -> Result<T, Error> {
        let Gather {
            parts,
            mut failures,
            ..
        } = self;
        parts
            .into_iter()
            .next()
            .map(|(_, part)| part)
            .ok_or_else(|| {
                failures
                    .drain(..)
                    .next()
                    .unwrap_or_else(|| Error::Unavailable("no part to gather".into()))
            })
    }

    /// Each part through `f`. The order stays what it was.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Gather<U, O> {
        Gather {
            parts: self.parts.into_iter().map(|(r, p)| (r, f(p))).collect(),
            failures: self.failures,
            order: PhantomData,
        }
    }

    /// Each part through `f`; a part for which `f` fails becomes a
    /// failure.
    pub fn try_map<U>(self, mut f: impl FnMut(T) -> Result<U, Error>) -> Gather<U, O> {
        let mut failures = self.failures;
        let mut parts = Vec::with_capacity(self.parts.len());
        for (rank, part) in self.parts {
            match f(part) {
                Ok(p) => parts.push((rank, p)),
                Err(e) => failures.push(e),
            }
        }
        Gather {
            parts,
            failures,
            order: PhantomData,
        }
    }

    /// Combines the parts into one, the identity if there are none. The
    /// combiner's laws must allow the parts' order: unordered parts need a
    /// [`CommutativeMonoid`], ordered ones a [`Monoid`]. Failures are left
    /// out; check them first with [`Gather::all`] or [`Gather::at_least`].
    pub fn reduce(self) -> T
    where
        T: Reduce<O>,
    {
        self.parts
            .into_iter()
            .map(|(_, part)| part)
            .fold(T::identity(), T::combine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algebra::{Max, SetUnion, Sum};

    #[test]
    fn reduces_unordered_parts_with_a_commutative_monoid() {
        let g = Gather::unordered([Sum(3u64), Sum(4), Sum(5)]);
        assert_eq!(g.reduce(), Sum(12));
        let g = Gather::unordered([Max::of(3), Max::of(9), Max::of(1)]);
        assert_eq!(g.reduce(), Max::of(9));
        let empty: Gather<SetUnion<u8>> = Gather::unordered([]);
        assert_eq!(empty.reduce(), SetUnion(Default::default()));
    }

    #[test]
    fn keeps_ranks_and_failures() {
        let g = Gather::from_results([
            Ok(1),
            Err(Error::Cancelled),
            Ok(3),
            Err(Error::Unavailable("gone".into())),
        ]);
        assert_eq!((g.len(), g.failures().len()), (2, 2));
        let g = g.at_least(2).unwrap();
        assert!(matches!(g.all(), Err(Error::Cancelled)));

        let g = Gather::from_results([Err(Error::Denied("no".into())), Ok(7)]);
        assert!(matches!(g.at_least(2), Err(Error::Denied(_))));

        let g = Gather::from_results([Ok("b"), Err(Error::Cancelled), Ok("c")]);
        assert_eq!(
            g.map(str::to_uppercase).ordered().into_vec(),
            vec!["B".to_string(), "C".to_string()]
        );

        let g = Gather::from_results([Ok("1"), Ok("x")]);
        let parsed = g.try_map(|s| {
            s.parse::<u64>()
                .map(Sum)
                .map_err(|e| Error::Invalid(e.to_string()))
        });
        assert_eq!(parsed.failures().len(), 1);
        assert_eq!(parsed.first().unwrap(), Sum(1));
        let none: Gather<u8> = Gather::from_results([]);
        assert!(matches!(none.first(), Err(Error::Unavailable(_))));
    }
}
