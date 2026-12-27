//! Function laws as types.
//!
//! A function either reads or changes something, and its receiver says
//! which. `&self` reads, and `&mut self` changes. The split cannot be
//! avoided, because repeating a read is free and repeating a change is not.
//!
//! * [`Reads`] is a function that takes `&self`. It changes nothing, so
//!   NoXerve may run a call again, send a second copy to another worker,
//!   or run copies at once. It may call only functions that read. In the
//!   package's manifest its law is `read-only`.
//! * [`Changes`] is a function that takes `&mut self`. Today NoXerve runs
//!   each of its calls at most once, and never sends one again, so a call
//!   whose outcome is unknown must not be sent again blindly. Exactly once
//!   by default, under an effect key NoXerve derives from the call's place
//!   in its call tree, is planned. It may call any function. In the
//!   package's manifest its law is `once`.
//!
//! A function's law is also the grade of the `self` it runs with, the
//! view of the service that the macro gives each call and that no other
//! call shares. [`MayChange`] and [`CallableFrom`] bound what each grade
//! may do, so a function that reads and calls a function that changes, or
//! a helper that takes `&mut self`, does not compile. `start` runs with the
//! grade [`Start`], which reads, as every worker runs it, and whose calls
//! have no deadline to inherit.
//!
//! A service whose manifest keeps a `[laws]` table, and whose `Guest` is
//! written by hand, gets [`Function`](crate::Function) handles typed by
//! the manifest's laws, which also name `Idempotent` and `Keyed`, the
//! grades the manifest and the protocol keep, which the attribute form
//! never gives.

/// A function law, [`Reads`] or [`Changes`], or one of the grades only the
/// manifest form uses; or [`Start`], the grade of `start`.
pub trait Law: sealed::Sealed {
    /// The law's name in `[laws]`.
    const NAME: &'static str;

    /// Whether the calls made under this grade have a deadline to inherit:
    /// [`Inherits`](crate::calls::Inherits), or
    /// [`Unbounded`](crate::calls::Unbounded) in `start`.
    #[doc(hidden)]
    type Bound;
}

/// A function that takes `&self`. It reads, and changes nothing. A call
/// may be run again, sent to a second worker or run at once with others.
/// The manifest's `read-only`.
#[derive(Clone, Copy, Debug)]
pub struct Reads;

/// A function that takes `&mut self`. It changes something. Today NoXerve
/// runs each call at most once; exactly once by default, with every other
/// copy of the call answering with the first run's outcome, is planned.
/// The manifest's `once`.
#[derive(Clone, Copy, Debug)]
pub struct Changes;

/// `idempotent` in a manifest's `[laws]`, where running the function twice
/// has the effect of running it once. Only a handle of a service that writes
/// `[laws]` by hand has it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Idempotent;

/// `once` with an effect key, in a manifest's `[laws]`. The function runs
/// at most once for each value of the parameter the manifest names. Only a
/// handle of a service that writes `[laws]` by hand has it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Keyed;

/// The grade of `start`. Every worker runs `start`, so it reads, as a call
/// to every worker does. One-time setup is a function that takes
/// `&mut self`, or, once keyed objects exist (planned), an object keyed by
/// `()`. It runs for no call, so the calls it makes have no deadline to
/// inherit, and each states one with `.within(d)`.
#[derive(Clone, Copy, Debug)]
pub struct Start;

use crate::calls::{Inherits, Unbounded};

impl Law for Reads {
    const NAME: &'static str = "read-only";
    type Bound = Inherits;
}
impl Law for Changes {
    const NAME: &'static str = "once";
    type Bound = Inherits;
}
impl Law for Idempotent {
    const NAME: &'static str = "idempotent";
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

/// The grade that may change something, [`Changes`]. A helper that takes
/// `&mut self` is only on its views, so a function that reads, and
/// `start`, cannot call it.
#[diagnostic::on_unimplemented(
    message = "a function that takes `&self` reads, and changes nothing, but this changes something",
    label = "changes something",
    note = "take `&mut self` in the function that makes this call; its calls then run at most once, and exactly once when NoXerve derives effect keys"
)]
pub trait MayChange: Law {}

impl MayChange for Changes {}

/// `Self`, a callee's law, may be called from a function whose law is `G`:
/// a function that reads from every function, and a function that changes
/// only from functions that change.
#[diagnostic::on_unimplemented(
    message = "a function that takes `&self` reads, and cannot call a function that takes `&mut self`",
    label = "this function changes something",
    note = "take `&mut self` in the caller too, since a call that reads may be run again or twice at once, and would change things again"
)]
pub trait CallableFrom<G: Law>: Law {}

impl<G: Law> CallableFrom<G> for Reads {}
impl<G: MayChange> CallableFrom<G> for Changes {}

/// The laws whose calls may go to every worker at once, [`Reads`] only,
/// through `on_all` or [`Function::broadcast`](crate::Function::broadcast).
/// A worker keeps nothing of its own (rule S1), so the same change sent to
/// every worker would take effect as many times as the group has workers,
/// a number that placement decides.
#[diagnostic::on_unimplemented(
    message = "only a function that reads may be called on every worker",
    label = "this function changes something",
    note = "workers keep nothing of their own, so a change made on every worker would take effect once per worker, as many times as placement gives workers; make the change once, with or without `.by_key(..)`"
)]
pub trait ToEveryWorker: Law {}

impl ToEveryWorker for Reads {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Reads {}
    impl Sealed for super::Changes {}
    impl Sealed for super::Idempotent {}
    impl Sealed for super::Keyed {}
    impl Sealed for super::Start {}
}
