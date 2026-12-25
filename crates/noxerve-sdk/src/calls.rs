//! Typed calls to the service's own functions, and doing several things
//! at once.
//!
//! In a service written with `#[noxerve::service]` on its `impl`, every
//! exported function is a method of `self` that returns a [`Call`]: the
//! function, its typed arguments and where it may run. Awaiting the call
//! runs it, on a worker the runtime library chooses, and gives its typed
//! result:
//!
//! ```ignore
//! let quote = self.price(item).await?;               // any worker, by load
//! let left = self.left(event).by_key(&event).await?; // the worker for the key
//! let top: Max<u64> = self.count(q).on_all().all().await?; // every worker
//! ```
//!
//! No call names a worker, and none sets a duration: the runtime library
//! repeats a call only as the callee's law allows, and the host ends it.
//!
//! [`Spread`] runs one task per item and gathers the parts; a [`Gather`]
//! combines them by the laws of the result's type ([`FromParts`]), so that
//! parts that arrive in any order need a commutative combiner. `join!`
//! runs a fixed number of different tasks. There is no `spawn`: no task
//! outlives the function that started it.
//!
//! Until a component can wait on several calls at once, the tasks of a
//! spread run one after another, which is one of the orders the law
//! allows, and the API does not change when they run at once.

use std::collections::VecDeque;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;

use crate::algebra::{Combine, CommutativeMonoid, Monoid};
use crate::gather::{Ordered, Unordered};
use crate::law::{CallableFrom, Keyed, Law, RunsHere};
use crate::value::FromValue;
use crate::{Error, Payload, Value};

/// A task: a future of one part, which borrows at most the call it runs
/// for.
pub type Task<'call, R> = Pin<Box<dyn Future<Output = Result<R, Error>> + 'call>>;

/// The function's body, for a call that runs on this worker: when it is
/// alone in its group, and for its own share of [`Call::on_all`]. Only a
/// function whose law [`RunsHere`] has one.
pub type Here<'call, R> = Box<dyn FnOnce() -> Task<'call, R> + 'call>;

/// How the host's refusal of a call with no other worker to run on
/// begins: `noxerve_runtime::host::NO_OTHER_WORKER`, which a test of the
/// runtime pins to this. The call then runs on this worker, if the worker
/// is alone in its group when it looks again: a callee's own error that
/// begins the same way is the callee's.
const NO_OTHER_WORKER: &str = "no-other-worker:";

/// How many refusals with no other worker a call takes, each followed by
/// a look at the group, before it gives the error to its caller: a count
/// of membership changes, not a time.
const REFUSALS: u32 = 3;

/// A view of the service whose grade, the law of the function it runs
/// for, is `Grade`: what `#[noxerve::service]` generates. A call is made
/// from a view, so its callee's law is checked against the grade of the
/// function that makes it.
#[doc(hidden)]
pub trait OfGrade {
    /// The law of the function the view runs for.
    type Grade: Law;
}

/// A call of one of the service's functions, whose law is `L` and whose
/// result is `R`. The only constructors are the methods
/// `#[noxerve::service]` generates on `self`.
#[must_use = "a call runs when it is awaited or spread"]
pub struct Call<'call, L, R> {
    function: &'static str,
    args: Result<Vec<Value>, Error>,
    key: Option<Vec<u8>>,
    /// The body, for a function whose law [`RunsHere`]; `None` for a keyed
    /// `once` one, which runs only through its effect record.
    here: Option<Here<'call, R>>,
    decode: fn(Value) -> Result<R, Error>,
    law: PhantomData<fn() -> L>,
}

impl<'call, L: RunsHere, R: 'call> Call<'call, L, R> {
    /// A call of `function` (`interface.function`) from `view`, with its
    /// arguments, its body for a call that runs on this worker, and the
    /// reading of its result. The callee's law must be callable from the
    /// view's grade. Only generated code makes one.
    #[doc(hidden)]
    pub fn __new<V: OfGrade>(
        view: &V,
        function: &'static str,
        args: Result<Vec<Value>, Error>,
        here: Here<'call, R>,
        decode: fn(Value) -> Result<R, Error>,
    ) -> Self
    where
        L: CallableFrom<V::Grade>,
    {
        let _ = view;
        Call {
            function,
            args,
            key: None,
            here: Some(here),
            decode,
            law: PhantomData,
        }
    }
}

impl<'call, R: 'call> Call<'call, Keyed, R> {
    /// A call of the keyed `once` function `function` from `view`, with its
    /// arguments and the reading of its result. It has no body to run on
    /// this worker: it runs only through its effect record. Only generated
    /// code makes one.
    #[doc(hidden)]
    pub fn __keyed<V: OfGrade>(
        view: &V,
        function: &'static str,
        args: Result<Vec<Value>, Error>,
        decode: fn(Value) -> Result<R, Error>,
    ) -> Self
    where
        Keyed: CallableFrom<V::Grade>,
    {
        let _ = view;
        Call {
            function,
            args,
            key: None,
            here: None,
            decode,
            law: PhantomData,
        }
    }
}

impl<'call, L: Law, R: 'call> Call<'call, L, R> {
    /// Runs the call on the worker responsible for `key`, unless that one
    /// is overloaded: the first worker placement ranks for it, this one
    /// left out, then the next in rank. Alone in its group, this worker
    /// runs it, unless the function is keyed `once`.
    pub fn by_key(mut self, key: impl AsKey) -> Self {
        self.key = Some(key.key_bytes());
        self
    }

    /// Runs the call on every worker of the group, each once, and gathers
    /// the answers. This worker runs its own share itself, so a keyed
    /// `once` function, which runs only through its effect record, has no
    /// `on_all`. The answers have no order, so the gather has no
    /// [`in_order`](Gather::in_order).
    pub fn on_all(self) -> AllWorkers<'call, R>
    where
        L: RunsHere,
    {
        let Call {
            function,
            args,
            here,
            decode,
            ..
        } = self;
        let all: AllTask<'call, R> = Box::pin(async move {
            let payload = match args.and_then(|a| Payload::encode(&Value::List(a))) {
                Ok(p) => p,
                Err(e) => return vec![Err(e)],
            };
            if alone() {
                return Vec::new();
            }
            use crate::__private::platform::peer;
            peer::broadcast(function, payload)
                .into_iter()
                .map(|(_, reply)| reply.and_then(|p| decode(p.decode()?)))
                .collect()
        });
        let here = here.expect("a call whose law runs here has its body");
        AllWorkers(Gather {
            tasks: VecDeque::from([here()]),
            all: Some(all),
            ready: VecDeque::new(),
            order: PhantomData,
        })
    }
}

/// The failure of a call of the keyed `once` function `function` from a
/// worker alone in its group: no other worker can run it through its
/// effect record, and this one does not run it in place.
fn keyed_alone(function: &str) -> Error {
    Error::Unavailable(format!(
        "`{function}` is `once` with an effect key, and runs only through its effect \
         record on another worker of the group; this worker is alone in it"
    ))
}

/// Whether this worker is alone in its group: then a call has no other
/// worker to run on.
fn alone() -> bool {
    crate::__private::platform::group::peers().len() <= 1
}

/// Awaiting a call runs it, on a worker the runtime library chooses, and
/// gives its result. It runs on this worker when there is no other to run
/// on, unless the function is keyed `once`: that one fails then.
impl<'call, L: Law, R: 'call> IntoFuture for Call<'call, L, R> {
    type Output = Result<R, Error>;
    type IntoFuture = Task<'call, R>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Call {
                function,
                args,
                key,
                here,
                decode,
                ..
            } = self;
            let args = args?;
            let run_here = |here: Option<Here<'call, R>>| -> Task<'call, R> {
                match here {
                    Some(here) => here(),
                    None => Box::pin(std::future::ready(Err(keyed_alone(function)))),
                }
            };
            let mut refused = 0;
            loop {
                if alone() {
                    return run_here(here).await;
                }
                match send(function, key.as_deref(), args.clone()) {
                    // The host refused the call: the group shrank to this
                    // worker since `alone` looked. Alone now, the worker
                    // runs it; if another joined meanwhile, the call goes
                    // out again. A callee's own error that begins the same
                    // way is the callee's, after so many refusals.
                    Err(Error::Invalid(m))
                        if m.starts_with(NO_OTHER_WORKER) && refused < REFUSALS =>
                    {
                        refused += 1;
                    }
                    reply => return decode(reply?),
                }
            }
        })
    }
}

/// Sends a call through the host, and decodes its reply.
fn send(function: &str, key: Option<&[u8]>, args: Vec<Value>) -> Result<Value, Error> {
    use crate::__private::platform::peer;
    let payload = Payload::encode(&Value::List(args))?;
    let reply = match key {
        Some(key) => peer::call_key(key, 0, function, payload),
        None => peer::call_any(function, payload),
    }?;
    reply.decode()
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

/// The parts of a broadcast: one host call, which answers for every other
/// worker.
type AllTask<'call, R> = Pin<Box<dyn Future<Output = Vec<Result<R, Error>>> + 'call>>;

/// The parts of several tasks, combined when they are awaited. `O` says
/// whether the parts have an order: [`Unordered`] by default, [`Ordered`]
/// after [`in_order`](Gather::in_order).
#[must_use = "a gather runs when one of its methods is awaited"]
pub struct Gather<'call, R, O = Unordered> {
    tasks: VecDeque<Task<'call, R>>,
    all: Option<AllTask<'call, R>>,
    ready: VecDeque<Result<R, Error>>,
    order: PhantomData<fn() -> O>,
}

impl<'call, R, O> Gather<'call, R, O> {
    /// The next part, or `None` when every task has given its part.
    async fn next(&mut self) -> Option<Result<R, Error>> {
        if let Some(r) = self.ready.pop_front() {
            return Some(r);
        }
        if let Some(task) = self.tasks.pop_front() {
            return Some(task.await);
        }
        let all = self.all.take()?;
        self.ready.extend(all.await);
        self.ready.pop_front()
    }

    /// Every part, combined by the laws of `C`. The first failure ends the
    /// gather, and the tasks that have not run are dropped.
    pub async fn all<C: FromParts<R, O>>(mut self) -> Result<C, Error> {
        let mut parts = Vec::new();
        while let Some(part) = self.next().await {
            parts.push(part?);
        }
        Ok(C::from_parts(parts))
    }

    /// The first `k` parts that come back, combined; the rest are dropped.
    /// Fails when fewer than `k` can come back, with the last failure.
    pub async fn at_least<C: FromParts<R, O>>(mut self, k: usize) -> Result<C, Error> {
        let mut parts = Vec::new();
        let mut last = None;
        while parts.len() < k {
            match self.next().await {
                Some(Ok(part)) => parts.push(part),
                Some(Err(e)) => last = Some(e),
                None => {
                    return Err(last.unwrap_or_else(|| {
                        Error::Unavailable(format!(
                            "{} of the {k} parts asked for came back",
                            parts.len()
                        ))
                    }));
                }
            }
        }
        Ok(C::from_parts(parts))
    }

    /// The first part that comes back; the rest are dropped. Fails with
    /// the last failure when none comes back.
    pub async fn first(mut self) -> Result<R, Error> {
        let mut last = None;
        while let Some(part) = self.next().await {
            match part {
                Ok(part) => return Ok(part),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| Error::Unavailable("no part to gather".into())))
    }
}

/// The answers of every worker of the group to a call, which have no
/// order: what [`Call::on_all`] gives. They combine as the parts of a
/// [`Gather`] in any order do.
#[must_use = "the answers are gathered when one of its methods is awaited"]
pub struct AllWorkers<'call, R>(Gather<'call, R>);

impl<'call, R> AllWorkers<'call, R> {
    /// Every answer, combined by the laws of `C`. The first failure ends
    /// the gather.
    pub async fn all<C: FromParts<R, Unordered>>(self) -> Result<C, Error> {
        self.0.all().await
    }

    /// The first `k` answers that come back, combined. Fails when fewer
    /// than `k` can come back, with the last failure.
    pub async fn at_least<C: FromParts<R, Unordered>>(self, k: usize) -> Result<C, Error> {
        self.0.at_least(k).await
    }

    /// The first answer that comes back. Fails with the last failure when
    /// none comes back.
    pub async fn first(self) -> Result<R, Error> {
        self.0.first().await
    }
}

impl<'call, R> Gather<'call, R, Unordered> {
    /// The parts in the order of the items, for a combiner that is only
    /// associative, such as [`FloatSum`].
    pub fn in_order(self) -> Gather<'call, R, Ordered> {
        Gather {
            tasks: self.tasks,
            all: self.all,
            ready: self.ready,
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

/// A task group over the items of an iterator: one task per item.
pub trait Spread: IntoIterator + Sized {
    /// Starts `f` for each item, and gathers the parts. Nothing runs until
    /// the gather is awaited.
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
            tasks: self
                .into_iter()
                .map(f)
                .map(|t| -> Task<'call, R> { Box::pin(t.into_future()) })
                .collect(),
            all: None,
            ready: VecDeque::new(),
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

    #[test]
    fn a_float_sum_adds_in_the_order_of_the_items() {
        let f = |x: f64| async move { Ok::<_, Error>(x) };
        let sum: FloatSum = now([0.1, 0.2, 0.3].spread(f).in_order().all()).unwrap();
        assert_eq!(sum.0, (0.1 + 0.2) + 0.3);
    }

    #[test]
    fn a_failure_ends_the_gather_and_drops_the_rest() {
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
        assert_eq!(ran.get(), 2);
    }

    #[test]
    fn at_least_and_first_take_what_they_need() {
        let task = |x: u64| async move {
            if x % 2 == 0 {
                Err(Error::Timeout)
            } else {
                Ok(x)
            }
        };
        let two: Sum<u64> = now([2u64, 1, 4, 3, 5].spread(task).at_least(2)).unwrap();
        assert_eq!(two, Sum(4));
        assert_eq!(now([2u64, 3].spread(task).first()).unwrap(), 3);
        let short: Result<Sum<u64>, _> = now([1u64, 2].spread(task).at_least(2));
        assert!(matches!(short, Err(Error::Timeout)));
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
