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

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::ReadOnly {}
    impl Sealed for super::Idempotent {}
    impl Sealed for super::Once {}
    impl Sealed for super::Keyed {}
}
