//! Typed calls to the service's own functions, and doing several things
//! at once.
//!
//! In a service written with `#[noxerve::service]` on its `impl`, every
//! exported function is a method of `self` that returns a [`Call`]: the
//! function, its typed arguments and where it may run. Awaiting the call
//! runs it, on a worker NoXerve chooses, and gives its typed result:
//!
//! ```ignore
//! let quote = self.price(item).await?;               // any worker, by load
//! let left = self.left(event).by_key(&event).await?; // the worker for the key
//! let top: Max<u64> = self.count(q).on_all().all().await?; // every worker
//! ```
//!
//! No call names a worker or sets a retry: NoXerve chooses the worker, and
//! repeats a call only as the callee's law allows. It may choose this
//! worker: then the call runs in place, as another task of this instance.
//! A call ends by the deadline of the call it runs for, which the host
//! carries; `.within(d)` only ends it sooner. A call made in `start`, which
//! runs for no call, has no deadline to inherit: it does not compile
//! without `.within(d)`.
//!
//! [`Spread`] runs one task per item, all at once, and gathers the parts; a
//! [`Gather`] combines them by the laws of the result's type
//! ([`FromParts`]), so that parts that arrive in any order need a
//! commutative combiner. `join!` runs a fixed number of different tasks at
//! once. The first failure ends a gather, and a gather that has what it
//! asked for ends too: the tasks still running are dropped, and dropping a
//! call cancels it. There is no `spawn`: no task outlives the function that
//! started it.

use std::collections::VecDeque;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use crate::__private::platform::call::{self as host, Route};
use crate::__private::platform::values::Value as WitValue;
use crate::algebra::{Combine, CommutativeMonoid, Monoid};
use crate::gather::{Ordered, Unordered};
use crate::law::{CallableFrom, Law, ToEveryWorker};
use crate::payload::{from_wit, to_wit};
use crate::value::FromValue;
use crate::{Error, Value};

/// A task: a future of one part, which borrows at most the call it runs
/// for.
pub type Task<'call, R> = Pin<Box<dyn Future<Output = Result<R, Error>> + 'call>>;

/// A view of the service whose grade, the law of the function it runs
/// for, is `Grade`: what `#[noxerve::service]` generates. A call is made
/// from a view, so its callee's law is checked against the grade of the
/// function that makes it.
#[doc(hidden)]
pub trait OfGrade {
    /// The law of the function the view runs for.
    type Grade: Law;
}

/// A call that has a deadline: the one it inherits from the call it runs
/// for, or one `.within(d)` gave it.
#[derive(Clone, Copy, Debug)]
pub struct Inherits;

/// A call made in `start`, which runs for no call: it has no deadline
/// until `.within(d)` gives it one.
#[derive(Clone, Copy, Debug)]
pub struct Unbounded;

/// Whether a call has a deadline, so that it can run: [`Inherits`] does,
/// [`Unbounded`] does not.
#[diagnostic::on_unimplemented(
    message = "a call made in `start` has no deadline to inherit: give it one with `.within(d)`",
    label = "`start` runs for no call, so this call has no deadline",
    note = "every call ends by the deadline of the call it runs for, or sooner; `start` runs for none, so each call it makes states how long it may take"
)]
pub trait Bounded {}

impl Bounded for Inherits {}

/// A call of one of the service's functions, whose law is `L` and whose
/// result is `R`. `B` says whether it has a deadline: [`Inherits`], or
/// [`Unbounded`] in `start` until `.within(d)` gives it one. The only
/// constructors are the methods `#[noxerve::service]` generates on `self`.
#[must_use = "a call runs when it is awaited or spread"]
pub struct Call<'call, L, R, B = Inherits> {
    function: &'static str,
    args: Result<Vec<Value>, Error>,
    key: Option<Vec<u8>>,
    /// The bound `within` gave, in nanoseconds from when the call goes
    /// out.
    shorten: Option<u64>,
    decode: fn(Value) -> Result<R, Error>,
    law: PhantomData<fn() -> (L, B)>,
    call: PhantomData<&'call ()>,
}

impl<'call, L: Law, R: 'call> Call<'call, L, R> {
    /// A call of `function` (`interface.function`) from `view`, with its
    /// arguments and the reading of its result. The callee's law must be
    /// callable from the view's grade; the call has a deadline unless the
    /// view is `start`'s. Only generated code makes one.
    #[doc(hidden)]
    pub fn __new<V: OfGrade>(
        view: &V,
        function: &'static str,
        args: Result<Vec<Value>, Error>,
        decode: fn(Value) -> Result<R, Error>,
    ) -> Call<'call, L, R, <V::Grade as Law>::Bound>
    where
        L: CallableFrom<V::Grade>,
    {
        let _ = view;
        Call {
            function,
            args,
            key: None,
            shorten: None,
            decode,
            law: PhantomData,
            call: PhantomData,
        }
    }
}

impl<'call, L: Law, R: 'call, B> Call<'call, L, R, B> {
    /// Runs the call on the worker responsible for `key`, unless that one
    /// is overloaded: the first worker placement ranks for it, then the
    /// next in rank. It may be this worker, and then the call runs in place.
    pub fn by_key(mut self, key: impl AsKey) -> Self {
        self.key = Some(key.key_bytes());
        self
    }

    /// Ends the call `within` from when it goes out, if the deadline it
    /// inherits is later: it never ends a call later. A call made in
    /// `start` has no deadline to inherit, and needs it.
    pub fn within(self, within: Duration) -> Call<'call, L, R, Inherits> {
        Call {
            function: self.function,
            args: self.args,
            key: self.key,
            shorten: Some(u64::try_from(within.as_nanos()).unwrap_or(u64::MAX)),
            decode: self.decode,
            law: PhantomData,
            call: PhantomData,
        }
    }

    /// Runs the call on every worker of the group, this one included, each
    /// once, all at once, and gathers the answers. Only a function that
    /// reads has it, since a worker keeps nothing of its own, and a change
    /// made on every worker would take effect once per worker. The answers have no
    /// order, so the gather has no [`in_order`](Gather::in_order).
    pub fn on_all(self) -> AllWorkers<'call, R>
    where
        L: ToEveryWorker,
        B: Bounded,
    {
        let args = self.args.map(|a| to_wit(&Value::List(a), Vec::new()));
        AllWorkers(Gather {
            source: Source::All(All {
                send: Some((self.function, args, self.shorten)),
                gather: None,
                decode: self.decode,
            }),
            order: PhantomData,
        })
    }
}

/// Awaiting a call runs it, through level 2's `call.call`, on a worker
/// NoXerve chooses, and gives its result. A call that ends by its
/// deadline, or whose caller's call is cancelled, fails with
/// [`Error::Cancelled`]. Dropping the future cancels the call.
impl<'call, L: Law, R: 'call, B: Bounded> IntoFuture for Call<'call, L, R, B> {
    type Output = Result<R, Error>;
    type IntoFuture = Task<'call, R>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Call {
                function,
                args,
                key,
                shorten,
                decode,
                ..
            } = self;
            let args = to_wit(&Value::List(args?), Vec::new());
            let route = match key {
                Some(key) => Route::Key(key),
                None => Route::Any,
            };
            let reply = host::call(route, function.to_string(), args, shorten).await?;
            // A typed result carries no callable: the functions whose
            // types do have no typed call.
            let (value, _) = from_wit(reply)?;
            decode(value)
        })
    }
}

/// A value that names the worker responsible for it: integers as their
/// big-endian bytes, text as its UTF-8 bytes, bytes as themselves.
pub trait AsKey {
    /// The key's bytes, which placement ranks workers by.
    fn key_bytes(&self) -> Vec<u8>;
}

macro_rules! integer_keys {
    ($($t:ty)*) => {$(
        impl AsKey for $t {
            fn key_bytes(&self) -> Vec<u8> {
                self.to_be_bytes().to_vec()
            }
        }
    )*};
}
integer_keys!(i8 i16 i32 i64 i128 u8 u16 u32 u64 u128);

impl AsKey for str {
    fn key_bytes(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }
}

impl AsKey for String {
    fn key_bytes(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }
}

impl AsKey for [u8] {
    fn key_bytes(&self) -> Vec<u8> {
        self.to_vec()
    }
}

impl AsKey for Vec<u8> {
    fn key_bytes(&self) -> Vec<u8> {
        self.clone()
    }
}

impl<T: AsKey + ?Sized> AsKey for &T {
    fn key_bytes(&self) -> Vec<u8> {
        (**self).key_bytes()
    }
}

/// A gather of every worker, through one `call.gather`: the call, until
/// it is sent, and the gather, which dropping cancels.
struct All<R> {
    send: Option<(&'static str, Result<WitValue, Error>, Option<u64>)>,
    gather: Option<host::Gather>,
    decode: fn(Value) -> Result<R, Error>,
}

impl<R> All<R> {
    /// The next answer, or `None` once every worker answered.
    async fn next(&mut self) -> Option<Result<R, Error>> {
        if let Some((function, args, shorten)) = self.send.take() {
            let gather = host::Gather::new();
            if let Err(e) = args.and_then(|a| gather.add_all(function, a, shorten)) {
                return Some(Err(e));
            }
            self.gather = Some(gather);
        }
        let decode = self.decode;
        let (_, reply) = self.gather.as_ref()?.next().await?;
        Some(
            reply
                .and_then(from_wit)
                .and_then(|(value, _)| decode(value)),
        )
    }
}

/// Where a gather's parts come from: tasks, each in the slot of its item,
/// or a gather of every worker.
enum Source<'call, R> {
    Tasks {
        /// The tasks still running, each in the slot of its item.
        running: Vec<Option<Task<'call, R>>>,
        /// The parts that came back and are not taken yet, with their
        /// items' ranks.
        ready: VecDeque<(usize, Result<R, Error>)>,
    },
    All(All<R>),
}

/// The parts of several tasks, combined when they are awaited. `O` says
/// whether the parts have an order: [`Unordered`] by default, [`Ordered`]
/// after [`in_order`](Gather::in_order). Its tasks run at once, and
/// dropping it drops the tasks still running, which cancels their calls.
///
/// [`Unordered`] parts are combined in the order they arrive, which no run
/// repeats, and the types allow that only for what the order cannot
/// change. Only `all`, with a commutative combiner, gives the same answer
/// in every run that had the same parts. `first` and `at_least` take
/// whichever answers come first, so which parts they give depends on the
/// order of arrival, and they are read by their count. [`Ordered`] parts
/// are combined in the order of their items. A gather that fails with
/// every part in gives the first failure in the fixed order of failures,
/// the definite ones first, as the manifest form's gather does.
#[must_use = "a gather runs when one of its methods is awaited"]
pub struct Gather<'call, R, O = Unordered> {
    source: Source<'call, R>,
    order: PhantomData<fn() -> O>,
}

impl<'call, R, O> Gather<'call, R, O> {
    /// The next part that comes back, with the rank of its item, or `None`
    /// when every task has given its part. Every task still running is
    /// polled each time, so all of them run at once, and every call among
    /// them goes out at the first poll.
    async fn next(&mut self) -> Option<(usize, Result<R, Error>)> {
        match &mut self.source {
            Source::Tasks { running, ready } => {
                std::future::poll_fn(|cx| {
                    if let Some(part) = ready.pop_front() {
                        return Poll::Ready(Some(part));
                    }
                    let mut left = false;
                    for (rank, slot) in running.iter_mut().enumerate() {
                        let Some(task) = slot else {
                            continue;
                        };
                        match task.as_mut().poll(cx) {
                            Poll::Ready(part) => {
                                *slot = None;
                                ready.push_back((rank, part));
                            }
                            Poll::Pending => left = true,
                        }
                    }
                    match ready.pop_front() {
                        Some(part) => Poll::Ready(Some(part)),
                        None if left => Poll::Pending,
                        None => Poll::Ready(None),
                    }
                })
                .await
            }
            Source::All(all) => all.next().await.map(|part| (0, part)),
        }
    }

    /// Every part, combined by the laws of `C`. The first failure to come
    /// back ends the gather, and the tasks still running are dropped, so
    /// which failure it gives depends on the order of arrival.
    pub async fn all<C: FromParts<R, O>>(mut self) -> Result<C, Error> {
        let mut parts = Vec::new();
        while let Some((rank, part)) = self.next().await {
            parts.push((rank, part?));
        }
        Ok(C::from_parts(in_rank(parts)))
    }

    /// The first `k` parts that come back, combined; the tasks still
    /// running are dropped. Which parts they are depends on the order of
    /// arrival. Fails when fewer than `k` can come back, with the first of
    /// the failures in their fixed order.
    pub async fn at_least<C: FromParts<R, O>>(mut self, k: usize) -> Result<C, Error> {
        let mut parts = Vec::new();
        let mut least = None;
        while parts.len() < k {
            match self.next().await {
                Some((rank, Ok(part))) => parts.push((rank, part)),
                Some((_, Err(e))) => least = Some(lesser(least, e)),
                None => {
                    return Err(least.unwrap_or_else(|| {
                        Error::Unavailable(format!(
                            "{} of the {k} parts asked for came back",
                            parts.len()
                        ))
                    }));
                }
            }
        }
        Ok(C::from_parts(in_rank(parts)))
    }

    /// The first part that comes back, which depends on the order of
    /// arrival; the tasks still running are dropped. Fails with the first
    /// of the failures in their fixed order when none comes back.
    pub async fn first(mut self) -> Result<R, Error> {
        let mut least = None;
        while let Some((_, part)) = self.next().await {
            match part {
                Ok(part) => return Ok(part),
                Err(e) => least = Some(lesser(least, e)),
            }
        }
        Err(least.unwrap_or_else(|| Error::Unavailable("no part to gather".into())))
    }
}

/// The lesser of two failures in the fixed order of failures.
fn lesser(least: Option<Error>, e: Error) -> Error {
    match least {
        Some(l) if crate::gather::order_of(&l) <= crate::gather::order_of(&e) => l,
        _ => e,
    }
}

/// The parts, in the order of their items: the order an [`Ordered`]
/// gather combines them in.
fn in_rank<R>(mut parts: Vec<(usize, R)>) -> Vec<R> {
    parts.sort_by_key(|(rank, _)| *rank);
    parts.into_iter().map(|(_, part)| part).collect()
}

/// The answers of every worker of the group to a call, which have no
/// order, and which [`Call::on_all`] gives. They combine as the parts of a
/// [`Gather`] in any order do, in the order they arrive, and the types
/// allow only what that order cannot change.
#[must_use = "the answers are gathered when one of its methods is awaited"]
pub struct AllWorkers<'call, R>(Gather<'call, R>);

impl<'call, R> AllWorkers<'call, R> {
    /// Every answer, combined by the laws of `C`. The first failure ends
    /// the gather.
    pub async fn all<C: FromParts<R, Unordered>>(self) -> Result<C, Error> {
        self.0.all().await
    }

    /// The first `k` answers that come back, combined, which depend on
    /// the order of arrival. Fails when fewer than `k` can come back, with
    /// the first of the failures in their fixed order.
    pub async fn at_least<C: FromParts<R, Unordered>>(self, k: usize) -> Result<C, Error> {
        self.0.at_least(k).await
    }

    /// The first answer that comes back, which depends on the order of
    /// arrival. Fails with the first of the failures in their fixed order
    /// when none comes back.
    pub async fn first(self) -> Result<R, Error> {
        self.0.first().await
    }
}

impl<'call, R> Gather<'call, R, Unordered> {
    /// The parts in the order of the items, for a combiner that is only
    /// associative, such as [`FloatSum`].
    pub fn in_order(self) -> Gather<'call, R, Ordered> {
        Gather {
            source: self.source,
            order: PhantomData,
        }
    }
}

impl<'call, R> Gather<'call, R, Ordered> {
    /// Every part, in the order of the items.
    pub async fn list(self) -> Result<Vec<R>, Error> {
        self.all::<Parts<R>>().await.map(|p| p.0)
    }
}

/// The parts themselves, in order: what [`Gather::list`] gives.
struct Parts<R>(Vec<R>);

impl<R> sealed::Sealed<R, Ordered> for Parts<R> {}

impl<R> FromParts<R, Ordered> for Parts<R> {
    fn from_parts(parts: Vec<R>) -> Self {
        Parts(parts)
    }
}

/// A task group over the items of an iterator: one task per item, all
/// at once.
pub trait Spread: IntoIterator + Sized {
    /// Makes a task with `f` for each item, and gathers the parts. Nothing
    /// runs until the gather is awaited; then every task runs at once.
    fn spread<'call, F, T, R>(self, f: F) -> Gather<'call, R>
    where
        F: FnMut(Self::Item) -> T,
        T: IntoFuture<Output = Result<R, Error>>,
        T::IntoFuture: 'call;
}

impl<I: IntoIterator> Spread for I {
    fn spread<'call, F, T, R>(self, f: F) -> Gather<'call, R>
    where
        F: FnMut(Self::Item) -> T,
        T: IntoFuture<Output = Result<R, Error>>,
        T::IntoFuture: 'call,
    {
        Gather {
            source: Source::Tasks {
                running: self
                    .into_iter()
                    .map(f)
                    .map(|t| -> Option<Task<'call, R>> { Some(Box::pin(t.into_future())) })
                    .collect(),
                ready: VecDeque::new(),
            },
            order: PhantomData,
        }
    }
}

/// `Self` can be made from the parts of a gather, of type `R`, that arrive
/// in order `O`: a commutative monoid that can be made from `R`, for
/// [`Unordered`] parts; any monoid, or [`FloatSum`], for [`Ordered`]
/// ones.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot combine the parts of a gather in order `{O}`",
    label = "parts that arrive in any order need a commutative combiner",
    note = "use a commutative combiner such as `Sum`, `Max` or `SetUnion`; call `.in_order()` first for one that is only associative, or `.in_order().list()` for the parts themselves"
)]
pub trait FromParts<R, O>: sealed::Sealed<R, O> + Sized {
    /// Combines the parts.
    fn from_parts(parts: Vec<R>) -> Self;
}

/// Only the SDK says what combines parts, from the laws a type declares
/// with `#[noxerve::laws]`: no type claims a combining by hand.
mod sealed {
    pub trait Sealed<R, O> {}
}

impl<R, C: CommutativeMonoid + From<R>> sealed::Sealed<R, Unordered> for C {}

impl<R, C: Monoid + From<R>> sealed::Sealed<R, Ordered> for C {}

impl<R, C: CommutativeMonoid + From<R>> FromParts<R, Unordered> for C {
    fn from_parts(parts: Vec<R>) -> Self {
        parts
            .into_iter()
            .map(C::from)
            .fold(C::identity(), Combine::combine)
    }
}

impl<R, C: Monoid + From<R>> FromParts<R, Ordered> for C {
    fn from_parts(parts: Vec<R>) -> Self {
        parts
            .into_iter()
            .map(C::from)
            .fold(C::identity(), Combine::combine)
    }
}

/// The sum of floats in the order of the items, from the left: one order
/// and one grouping, so every run gives the same bits. Float addition is
/// not associative, so there is no `Sum` of floats.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FloatSum(pub f64);

impl sealed::Sealed<f64, Ordered> for FloatSum {}

impl FromParts<f64, Ordered> for FloatSum {
    fn from_parts(parts: Vec<f64>) -> Self {
        FloatSum(parts.into_iter().fold(0.0, |a, b| a + b))
    }
}

/// Reads a call's result.
#[doc(hidden)]
pub fn decode<R: FromValue>(value: Value) -> Result<R, Error> {
    R::from_value(value)
}

/// Reads the result of a function that returns `Result<T, Error>`: its
/// error is the call's.
#[doc(hidden)]
pub fn decode_flat<T: FromValue>(value: Value) -> Result<T, Error> {
    Result::<T, Error>::from_value(value)?
}

/// A call's arguments, each converted to a NoxDataType value.
#[doc(hidden)]
pub fn args<const N: usize>(values: [Result<Value, Error>; N]) -> Result<Vec<Value>, Error> {
    values.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algebra::{Max, Sum};

    /// Polls a future that is ready at once.
    fn now<F: Future>(f: F) -> F::Output {
        crate::__private::block_on(f)
    }

    fn part(x: u64) -> Task<'static, u64> {
        Box::pin(async move { Ok(x) })
    }

    #[test]
    fn a_spread_combines_its_parts_by_their_laws() {
        let total: Sum<u64> = now((1..=4u64).spread(part).all()).unwrap();
        assert_eq!(total, Sum(10));
        let top: Max<u64> = now([3u64, 9, 4].spread(part).all()).unwrap();
        assert_eq!(top, Max::of(9));
        let parts = now([3u64, 1, 2].spread(part).in_order().list()).unwrap();
        assert_eq!(parts, [3, 1, 2]);
    }

    /// A gather that fails with every part in gives the first failure in
    /// the fixed order, whatever order the failures came in.
    #[test]
    fn a_failed_gather_gives_the_first_failure_in_the_fixed_order() {
        let fail = |n: u8| async move {
            Err::<u8, _>(match n {
                0 => Error::Cancelled,
                1 => Error::Invalid("b".into()),
                _ => Error::Invalid("a".into()),
            })
        };
        for items in [[0u8, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let first = now(items.spread(fail).first()).unwrap_err();
            assert!(matches!(&first, Error::Invalid(m) if m == "a"), "{first:?}");
            let some = now(items.spread(fail).at_least::<Sum<u8>>(1)).unwrap_err();
            assert!(matches!(&some, Error::Invalid(m) if m == "a"), "{some:?}");
        }
    }

    #[test]
    fn a_float_sum_adds_in_the_order_of_the_items() {
        let f = |x: f64| async move { Ok::<_, Error>(x) };
        let sum: FloatSum = now([0.1, 0.2, 0.3].spread(f).in_order().all()).unwrap();
        assert_eq!(sum.0, (0.1 + 0.2) + 0.3);
    }

    #[test]
    fn a_failure_ends_the_gather() {
        let ran = std::cell::Cell::new(0);
        let task = |x: u64| {
            let ran = &ran;
            async move {
                ran.set(ran.get() + 1);
                if x == 2 {
                    Err(Error::Remote("two".into()))
                } else {
                    Ok(x)
                }
            }
        };
        let got: Result<Sum<u64>, _> = now([1u64, 2, 3].spread(task).all());
        assert!(matches!(got, Err(Error::Remote(_))));
        // The tasks run at once: all three started before the failure
        // ended the gather.
        assert_eq!(ran.get(), 3);
    }

    #[test]
    fn at_least_and_first_take_what_they_need() {
        let task = |x: u64| async move {
            if x % 2 == 0 {
                Err(Error::Cancelled)
            } else {
                Ok(x)
            }
        };
        let two: Sum<u64> = now([2u64, 1, 4, 3, 5].spread(task).at_least(2)).unwrap();
        assert_eq!(two, Sum(4));
        assert_eq!(now([2u64, 3].spread(task).first()).unwrap(), 3);
        let short: Result<Sum<u64>, _> = now([1u64, 2].spread(task).at_least(2));
        assert!(matches!(short, Err(Error::Cancelled)));
    }

    /// Polls `f` until it is ready, at most `polls` times: a future that
    /// waits on another task of the same gather is ready only if the
    /// gather runs that task meanwhile.
    fn run<F: Future>(f: F, polls: usize) -> Option<F::Output> {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        (0..polls).find_map(|_| match f.as_mut().poll(&mut cx) {
            Poll::Ready(out) => Some(out),
            Poll::Pending => None,
        })
    }

    /// A task that waits until `flag` is set, by another task.
    async fn after(flag: &std::cell::Cell<bool>) {
        std::future::poll_fn(|_| {
            if flag.get() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }

    #[test]
    fn a_spread_runs_its_tasks_at_once() {
        // The first task waits on the second: run one after the other,
        // the spread would never end.
        let flag = std::cell::Cell::new(false);
        let task = |x: u64| {
            let flag = &flag;
            async move {
                if x == 0 {
                    after(flag).await;
                } else {
                    flag.set(true);
                }
                Ok::<_, Error>(x)
            }
        };
        let total: Option<Result<Sum<u64>, _>> = run([0u64, 1].spread(task).all(), 4);
        assert_eq!(total.unwrap().unwrap(), Sum(1));

        let flag = std::cell::Cell::new(false);
        let waits = async {
            after(&flag).await;
            Ok::<_, Error>("waited")
        };
        let sets = async {
            flag.set(true);
            Ok::<_, Error>(2u8)
        };
        let joined = run(crate::join!(waits, sets), 4).unwrap().unwrap();
        assert_eq!(joined, ("waited", 2));
    }

    /// Counts the tasks dropped before they ended.
    struct Dropped<'a>(&'a std::cell::Cell<u32>, bool);

    impl Drop for Dropped<'_> {
        fn drop(&mut self) {
            if !self.1 {
                self.0.set(self.0.get() + 1);
            }
        }
    }

    #[test]
    fn an_error_or_a_satisfied_gather_drops_the_tasks_still_running() {
        let dropped = std::cell::Cell::new(0);
        let never = std::cell::Cell::new(false);
        let task = |x: u64| {
            let (dropped, never) = (&dropped, &never);
            async move {
                let mut guard = Dropped(dropped, false);
                match x {
                    0 => Err(Error::Remote("zero".into())),
                    1 => {
                        guard.1 = true;
                        Ok(1)
                    }
                    _ => {
                        after(never).await;
                        Ok(x)
                    }
                }
            }
        };
        let failed: Option<Result<Sum<u64>, _>> = run([2u64, 3, 0].spread(task).all(), 4);
        assert!(matches!(failed, Some(Err(Error::Remote(_)))));
        // The two that wait were dropped with the gather; the one that
        // failed ended.
        assert_eq!(dropped.get(), 3);

        dropped.set(0);
        let first = run([2u64, 1, 3].spread(task).first(), 4);
        assert_eq!(first.unwrap().unwrap(), 1);
        assert_eq!(dropped.get(), 2);

        dropped.set(0);
        let joined = run(crate::join!(task(2), task(0)), 4);
        assert!(matches!(joined, Some(Err(Error::Remote(_)))));
        assert_eq!(dropped.get(), 2);
    }

    #[test]
    fn join_gives_a_tuple() {
        let (a, b) = now(crate::join!(part(1), async { Ok::<_, Error>("b") })).unwrap();
        assert_eq!((a, b), (1, "b"));
    }

    #[test]
    fn keys_are_bytes() {
        assert_eq!(7u64.key_bytes(), [0, 0, 0, 0, 0, 0, 0, 7]);
        assert_eq!("ada".key_bytes(), b"ada");
        assert_eq!(String::from("x").key_bytes(), b"x");
    }
}
