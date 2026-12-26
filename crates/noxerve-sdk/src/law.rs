//! Function laws as types.
//!
//! Every exported function declares one law in the `[laws]` table of
//! `manifest.toml` (see docs/packages.md). [`#[noxerve::service]`](crate::service)
//! reads it and gives each of the service's functions a
//! [`Function`](crate::Function) handle typed by its law: [`ReadOnly`],
//! [`Idempotent`], [`Once`], or [`Keyed`] for a `once` function that names
//! an effect key. No call sets a retry: NoXerve repeats a call only as its
//! callee's law allows.
//!
//! In a service written with `#[noxerve::service]` on its `impl`, a
//! function's law is also the grade of its `self`: the view of the service
//! that the function runs with. [`MayMerge`], [`MayAct`] and
//! [`CallableFrom`] bound what each grade may do, so a `read-only` function
//! that writes, or that calls a function that may write, does not compile.
//! `start` runs with the grade [`Start`], which may do what a `once`
//! function may, and whose calls have no deadline to inherit.

/// A function law: [`ReadOnly`], [`Idempotent`], [`Once`] or [`Keyed`];
/// or [`Start`], the grade of `start`.
pub trait Law: sealed::Sealed {
    /// The law's name in `[laws]`.
    const NAME: &'static str;

    /// Whether the calls made under this grade have a deadline to inherit:
    /// [`Inherits`](crate::calls::Inherits), or
    /// [`Unbounded`](crate::calls::Unbounded) in `start`.
    #[doc(hidden)]
    type Bound;
}

/// `read-only`: the function changes nothing, so a call may be retried,
/// sent to a second worker (hedged) or run concurrently with others.
#[derive(Clone, Copy, Debug)]
pub struct ReadOnly;

/// `idempotent`: running the function twice has the effect of running it
/// once, so a call may be retried and hedged.
#[derive(Clone, Copy, Debug)]
pub struct Idempotent;

/// `once`: a call runs at most once. It is never retried and never hedged.
#[derive(Clone, Copy, Debug)]
pub struct Once;

/// `once` with an effect key: the function runs at most once for each value
/// of its effect key, whichever worker of the callee's service a copy of a
/// call reaches, and every other copy answers with that run's outcome. So a
/// call may be retried and hedged.
#[derive(Clone, Copy, Debug)]
pub struct Keyed;

/// The grade of `start`: it may do what a `once` function may, and it
/// runs for no call, so the calls it makes have no deadline to inherit,
/// and each states one with `.within(d)`.
#[derive(Clone, Copy, Debug)]
pub struct Start;

use crate::calls::{Inherits, Unbounded};

impl Law for ReadOnly {
    const NAME: &'static str = "read-only";
    type Bound = Inherits;
}
impl Law for Idempotent {
    const NAME: &'static str = "idempotent";
    type Bound = Inherits;
}
impl Law for Once {
    const NAME: &'static str = "once";
    type Bound = Inherits;
}
impl Law for Keyed {
    const NAME: &'static str = "once";
    type Bound = Inherits;
}
impl Law for Start {
    const NAME: &'static str = "start";
    type Bound = Unbounded;
}

/// The laws whose functions may write merge state and call functions that
/// may write: [`Idempotent`], [`Keyed`] and [`Once`]. A function's law is
/// the grade of its `self`, so a write or a call that needs this bound is
/// refused in a `read-only` function at compile time.
#[diagnostic::on_unimplemented(
    message = "a `read-only` function changes nothing: this writes, or calls a function that may write, and needs an `idempotent` or `once` function",
    label = "needs an `idempotent` or `once` function",
    note = "a function's law is its grade: declare it `#[idempotent]` if a second copy of it changes nothing more than the first, or `#[once]`"
)]
pub trait MayMerge: Law {}

impl MayMerge for Idempotent {}
impl MayMerge for Keyed {}
impl MayMerge for Once {}
impl MayMerge for Start {}

/// The laws whose functions may act once: write linearizable state,
/// compare-and-set, use a hold, and call unkeyed `once` functions:
/// [`Keyed`] and [`Once`].
#[diagnostic::on_unimplemented(
    message = "this needs a `once` function, and this function's law is `{Self}`",
    label = "needs a `once` function",
    note = "a second copy of an `idempotent` or `read-only` call may run after other writes: a linearizable write, a compare-and-set, a hold or an unkeyed `once` call would act twice; declare the function `#[once]`, or `#[once(key = ..)]`"
)]
pub trait MayAct: MayMerge {}

impl MayAct for Keyed {}
impl MayAct for Once {}
impl MayAct for Start {}

/// `Self`, a callee's law, may be called from a function whose law is `G`:
/// `read-only` from every function; `idempotent` and keyed `once` from
/// `idempotent` and `once` ones; unkeyed `once` only from `once` ones.
#[diagnostic::on_unimplemented(
    message = "a `{G}` function cannot call a `{Self}` function",
    label = "a `{Self}` function"
)]
pub trait CallableFrom<G: Law>: Law {}

impl<G: Law> CallableFrom<G> for ReadOnly {}
impl<G: MayMerge> CallableFrom<G> for Idempotent {}
impl<G: MayMerge> CallableFrom<G> for Keyed {}
impl<G: MayAct> CallableFrom<G> for Once {}

/// The laws whose calls may go to every worker at once:
/// [`ReadOnly`], [`Idempotent`] and unkeyed [`Once`]. A keyed `once`
/// function runs only through its effect record, which takes each key
/// once whichever worker a copy reaches, so
/// [`Call::on_all`](crate::calls::Call::on_all), which sends the same
/// key to every worker, does not compile for it.
#[diagnostic::on_unimplemented(
    message = "a `once` function with an effect key runs only through its effect record, never in place on the calling worker",
    label = "a keyed `once` function",
    note = "`on_all` runs this worker's own share in place, which would write no effect record and could run the function twice for one key; call it with `.by_key(..)`, or without a route, so that it runs through its record"
)]
pub trait RunsHere: Law {}

impl RunsHere for ReadOnly {}
impl RunsHere for Idempotent {}
impl RunsHere for Once {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::ReadOnly {}
    impl Sealed for super::Idempotent {}
    impl Sealed for super::Once {}
    impl Sealed for super::Keyed {}
    impl Sealed for super::Start {}
}
