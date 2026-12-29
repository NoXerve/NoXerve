//! The answers of several calls, and what may be done with them.
//!
//! A [`Gather`] holds the parts that came back and the failures. The
//! replies of a broadcast are [`Unordered`], because they arrive in any
//! order, and no order of them is the same in every run. A gather of them
//! therefore keeps them in an order of their own, by their encoded bytes,
//! which says nothing of the calls they answer, and reducing them needs a
//! combiner whose result does not depend on the order, a
//! [`CommutativeMonoid`](crate::algebra::CommutativeMonoid). A plain
//! closure is not a combiner either, since it states no laws.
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

use crate::Error;
use crate::algebra::CommutativeMonoid;

/// Parts that arrive in any order.
#[derive(Clone, Copy, Debug)]
pub struct Unordered;

/// Parts in the order their calls were made.
#[derive(Clone, Copy, Debug)]
pub struct Ordered;

/// What a reduction of a gather needs of the parts' type, a
/// [`CommutativeMonoid`], since the parts arrive in any order.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot reduce parts that arrive in any order",
    label = "parts that arrive in any order need a `CommutativeMonoid`",
    note = "declare the combiner's laws with `#[noxerve::laws(...)]`, or build it from `Max`, `Min`, `Sum`, `SetUnion` and `MapUnion`"
)]
pub trait Reduce: CommutativeMonoid {}

impl<T: CommutativeMonoid> Reduce for T {}

/// The answers of several calls, which are the parts that came back and
/// the failures. Nothing in it depends on the order the answers arrived in,
/// which differs from run to run. The parts of a broadcast are kept in the
/// order of their encoded bytes, and the failures are kept with the
/// definite ones first, then by their text, so that a gather of the same
/// answers is the same gather in every run.
#[derive(Debug)]
#[must_use]
pub struct Gather<T> {
    parts: Vec<T>,
    failures: Vec<Error>,
}

impl<T> Gather<T> {
    /// Values taken as parts that may arrive in any order.
    pub fn unordered(parts: impl IntoIterator<Item = T>) -> Self {
        Gather {
            parts: parts.into_iter().collect(),
            failures: Vec::new(),
        }
    }

    /// The answers of calls, the parts in the order given.
    pub(crate) fn from_results(results: impl IntoIterator<Item = Result<T, Error>>) -> Self {
        let mut gather = Gather::unordered([]);
        for result in results {
            match result {
                Ok(part) => gather.parts.push(part),
                Err(e) => gather.failures.push(e),
            }
        }
        gather.settle();
        gather
    }

    /// Puts the failures in their fixed order.
    fn settle(&mut self) {
        self.failures.sort_by_cached_key(order_of);
    }

    /// How many parts came back.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    /// Whether no part came back.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The failures, in their fixed order.
    pub fn failures(&self) -> &[Error] {
        &self.failures
    }

    /// The gather, if every call answered.
    pub fn all(self) -> Result<Self, Error> {
        let calls = self.parts.len() + self.failures.len();
        self.at_least(calls)
    }

    /// The gather, if at least `k` calls answered. Otherwise the first
    /// failure in their fixed order, or `unavailable` if there was none.
    pub fn at_least(mut self, k: usize) -> Result<Self, Error> {
        if self.parts.len() >= k {
            Ok(self)
        } else if self.failures.is_empty() {
            Err(Error::Unavailable(format!(
                "{} of the {k} parts asked for came back",
                self.parts.len()
            )))
        } else {
            Err(self.failures.remove(0))
        }
    }

    /// The first part in the gather's order, which for a broadcast is the
    /// least by its encoded bytes. It is the same in every run that had the
    /// same parts. Fails with the first failure in their fixed order, or
    /// `unavailable`, when no part came back.
    pub fn first(self) -> Result<T, Error> {
        let Gather { parts, failures } = self;
        parts.into_iter().next().ok_or_else(|| {
            failures
                .into_iter()
                .next()
                .unwrap_or_else(|| Error::Unavailable("no part to gather".into()))
        })
    }

    /// Each part through `f`. `f` is a `Fn`, as it sees the parts in an
    /// order no run repeats, so it may keep nothing from one to the next.
    pub fn map<U>(self, f: impl Fn(T) -> U) -> Gather<U> {
        Gather {
            parts: self.parts.into_iter().map(f).collect(),
            failures: self.failures,
        }
    }

    /// Each part through `f`, a `Fn` as for [`Gather::map`]. A part for
    /// which `f` fails becomes a failure.
    pub fn try_map<U>(self, f: impl Fn(T) -> Result<U, Error>) -> Gather<U> {
        let mut gather = Gather {
            parts: Vec::with_capacity(self.parts.len()),
            failures: self.failures,
        };
        for part in self.parts {
            match f(part) {
                Ok(p) => gather.parts.push(p),
                Err(e) => gather.failures.push(e),
            }
        }
        gather.settle();
        gather
    }

    /// Combines the parts into one, the identity if there are none. The
    /// parts arrive in any order, so the combiner must be a
    /// [`CommutativeMonoid`]. Failures are left out. Check them first with
    /// [`Gather::all`] or [`Gather::at_least`].
    pub fn reduce(self) -> T
    where
        T: Reduce,
    {
        self.parts.into_iter().fold(T::identity(), T::combine)
    }
}

impl Gather<crate::Payload> {
    /// The replies of a broadcast, the parts in the order of their encoded
    /// bytes, which is the same in every run that had the same replies.
    pub(crate) fn from_replies(replies: Vec<Result<crate::Payload, Error>>) -> Self {
        let mut gather = Gather::from_results(replies);
        gather.parts.sort_by(|a, b| a.data.cmp(&b.data));
        gather
    }
}

/// Where a failure comes in a gather's fixed order. A definite failure
/// comes before an unknown outcome, so that a gather that had both gives
/// the definite one, and failures of one kind come by their text.
fn order_of(e: &Error) -> (u8, String) {
    match e {
        Error::NotFound(m) => (0, m.clone()),
        Error::Denied(m) => (1, m.clone()),
        Error::Invalid(m) => (2, m.clone()),
        Error::ReadOnly(m) => (3, m.clone()),
        Error::Refused(m) => (4, m.clone()),
        Error::Cycle(path) => (5, path.join(" -> ")),
        Error::Remote(m) => (6, m.clone()),
        Error::Unavailable(m) => (7, m.clone()),
        Error::Cancelled => (8, String::new()),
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
    fn keeps_parts_and_failures() {
        let g = Gather::from_results([
            Ok(1),
            Err(Error::Cancelled),
            Ok(3),
            Err(Error::Unavailable("gone".into())),
        ]);
        assert_eq!((g.len(), g.failures().len()), (2, 2));
        let g = g.at_least(2).unwrap();
        assert!(matches!(g.all(), Err(Error::Unavailable(_))));

        let g = Gather::from_results([Err(Error::Denied("no".into())), Ok(7)]);
        assert!(matches!(g.at_least(2), Err(Error::Denied(_))));

        let g = Gather::from_results([Ok("b"), Err(Error::Cancelled), Ok("c")]);
        let g = g.map(str::to_uppercase);
        assert_eq!((g.len(), g.failures().len()), (2, 1));

        // The failure given is the same whatever order the answers came in.
        let fails = |e: [Error; 2]| Gather::<u8>::from_results(e.map(Err)).first().unwrap_err();
        let denied = || Error::Denied("no".into());
        let invalid = || Error::Invalid("bad".into());
        assert!(matches!(fails([denied(), invalid()]), Error::Denied(_)));
        assert!(matches!(fails([invalid(), denied()]), Error::Denied(_)));
        // The replies of a broadcast come in the order of their bytes,
        // whatever order they arrived in.
        let reply = |n: i64| Ok(crate::Payload::encode(&crate::Value::Int(n)).unwrap());
        for replies in [vec![reply(2), reply(1)], vec![reply(1), reply(2)]] {
            let first = Gather::from_replies(replies).first().unwrap();
            assert_eq!(first.decode().unwrap(), crate::Value::Int(1));
        }
        // A definite failure comes before an unknown outcome.
        let unknown = || Error::Cancelled;
        assert!(matches!(fails([unknown(), invalid()]), Error::Invalid(_)));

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
