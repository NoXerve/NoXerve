//! Function laws as types.
//!
//! Every exported function declares one law in the `[laws]` table of
//! `manifest.toml` (see docs/packages.md). [`#[noxerve::service]`](crate::service)
//! reads it and gives each of the service's functions a
//! [`Function`](crate::Function) handle typed by its law: [`ReadOnly`],
//! [`Idempotent`], [`Once`], or [`Keyed`] for a `once` function that names
//! an effect key. Only handles to functions that [`MayRepeat`] have `retry`
//! and `hedge_after`, so code that would send a `once` call twice does not
//! compile, unless the callee takes each of its effect keys once.
//!
//! In a service written with `#[noxerve::service]` on its `impl`, a
//! function's law is also the grade of its `self`: the view of the service
//! that the function runs with. [`MayMerge`], [`MayAct`] and
//! [`CallableFrom`] bound what each grade may do, so a `read-only` function
//! that writes, or that calls a function that may write, does not compile.

/// A function law: [`ReadOnly`], [`Idempotent`], [`Once`] or [`Keyed`].
pub trait Law: sealed::Sealed {
    /// The law's name in `[laws]`.
    const NAME: &'static str;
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

impl Law for ReadOnly {
    const NAME: &'static str = "read-only";
}
impl Law for Idempotent {
    const NAME: &'static str = "idempotent";
}
impl Law for Once {
    const NAME: &'static str = "once";
}
impl Law for Keyed {
    const NAME: &'static str = "once";
}

/// The laws under which a call may be sent more than once: [`ReadOnly`],
/// [`Idempotent`] and [`Keyed`]. `retry` and `hedge_after` need it.
#[diagnostic::on_unimplemented(
    message = "a `once` function is never sent twice: `retry` and `hedge_after` need a `read-only` or `idempotent` function, or a `once` function with an effect key",
    label = "this function's law is `{Self}`",
    note = "rule S2: a function that is not idempotent is declared so, and nothing repeats it; declare it `idempotent` in [laws] only if running it twice has the effect of running it once, or name its effect key (`{{ law = \"once\", effect-key = \"..\" }}`) so that the callee takes each key once"
)]
pub trait MayRepeat: Law {}

impl MayRepeat for ReadOnly {}
impl MayRepeat for Idempotent {}
impl MayRepeat for Keyed {}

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

/// The laws under which this worker may run a call of the function itself,
/// in place, rather than send it: [`ReadOnly`], [`Idempotent`] and
/// unkeyed [`Once`]. A keyed `once` function runs only through its effect
/// record, which takes each key once whichever worker a copy reaches, and
/// a body run in place writes none. So a call of a keyed function has no
/// body to run here, and [`Call::on_all`](crate::calls::Call::on_all)
/// does not compile for it.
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
}
