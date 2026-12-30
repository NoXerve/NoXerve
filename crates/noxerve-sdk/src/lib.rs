//! The NoXerve SDK: write a NoXerve service in plain Rust.
//!
//! A service is a struct and an `impl`, each marked `#[noxerve::service]`.
//! Each exported function states its law by its receiver. `&self` reads,
//! and `&mut self` changes something.
//!
//! ```ignore
//! use noxerve::prelude::*;
//!
//! #[noxerve::service]
//! struct Notes;
//!
//! #[noxerve::service]
//! impl Notes {
//!     /// Returns `text` unchanged.
//!     pub fn echo(&self, text: String) -> String {
//!         text
//!     }
//! }
//! ```
//!
//! A function that reads may be run again, or twice at once, and NoXerve
//! does so where it helps. Today NoXerve runs each call of a function that
//! changes at most once, and never sends it again. Exactly once by
//! default, under an effect key that NoXerve derives from the call's place
//! in its call tree so that the author names no key, is planned. Every
//! call ends with its answer, with a failure, or with an unknown outcome,
//! which says that it may have taken effect ([`Error::is_unknown`]).
//! Today only a failure of a function that reads says that nothing
//! happened, since a function that changes something may fail after
//! changes it made, whatever kind its failure has, and a call that changes
//! something and whose outcome is unknown must not be sent again blindly.
//! Until NoXerve derives effect keys, a function that takes `&mut self` and
//! is marked `#[once(key = <parameter>)]` runs once for each value of that
//! parameter, and may be sent again.
//!
//! The struct's attribute generates the service's bindings from its world
//! (named in `manifest.toml`) and exports the service. The `impl`'s
//! attribute implements the world's exported interface with the `pub`
//! functions, and puts their laws in the component, where `cargo noxerve
//! pack` reads them into the package's manifest. A service whose manifest
//! keeps a `[laws]` table implements the interface's `Guest` trait by hand
//! instead, and puts only the struct's attribute on its type.
//!
//! What the SDK gives a service:
//!
//! * [`service`]: the attribute, on the struct and on the `impl`;
//! * [`law`]: what a function that reads and one that changes may do;
//! * [`Service`]: optional `start` and `stop` hooks, for a service that
//!   implements `Guest` by hand; with the attribute on the `impl`, they are
//!   functions marked `#[start]` and `#[stop]`;
//! * [`Result`] and [`bail!`]: one error type, and a function's own refusal;
//! * [`seeded`]: draws from a seed, the same on every worker;
//! * typed calls of the service's own functions, made from `self`, and
//!   [`calls::Spread`] and [`join!`], which run several calls at once
//!   ([`calls`]). A call ends by the deadline of the call it runs for,
//!   which the host carries; `.within(d)` only ends one sooner, and a call
//!   made from `start`, which has no deadline to inherit, must give it;
//! * `functions::<interface>::<FUNCTION>`, generated for a service with a
//!   `[laws]` table: a [`Function`] handle per exported function, typed by
//!   its law, for calls to other workers of the service, and [`Gather`],
//!   the answers of a broadcast;
//! * [`algebra`]: combiners and their laws; [`Gather::reduce`] needs a
//!   [`CommutativeMonoid`] for unordered parts, and [`laws`] declares the
//!   laws of a combiner of your own, with a test of each;
//! * [`callables`]: closures handed out as untyped callables;
//! * [`State`]: declared replicated state, read and written as [`Value`]s,
//!   opened with `self.state(name)`, which only a function that changes
//!   may write;
//! * [`View`]: the view's primitives, `state`, `invoke` and `manage`, which
//!   are a trait's so that every name on `self` is the service's own;
//! * [`Payload::encode`] and [`Payload::decode`]: NoxDataType values in and
//!   out of the WIT `payload` record; and `?` turns an [`Error`] into the
//!   `String` error a service's own functions often return;
//! * [`storage`]: the fixed paths of the declared storage spaces;
//! * [`info!`], [`warn!`], [`error!`], [`debug!`], [`trace!`]: logging
//!   through the host;
//! * [`my_id`], [`peers`]: this worker and its group, for logs and
//!   status;
//! * [`caller`]: who made the call this worker is running, as NoXerve
//!   checked the caller's credential;
//! * [`interim`]: holds, for the services that write `[laws]` by hand,
//!   until keyed objects take their place;
//! * [`platform`]: the raw `noxerve:platform` bindings of `types`, `group`
//!   and `log`. Calls to other workers go through typed calls and
//!   [`Function`] handles only, so that each carries its law, and state
//!   through [`State`], so that a function that reads cannot write it;
//! * [`kernel`]: the kernel interfaces, `dynamic` and `manage`, for a
//!   service in kernel mode only.
//!
//! The SDK has no way to name a node, or a worker to run a call.
//! Placement is NoXerve's (rule G1).
//!
//! The SDK builds components of platform level 2 only: a service's world
//! includes `noxerve:platform/service-worker@1.2.0`, its manifest declares
//! `min-level = 2`, and its calls go through level 2's `call` interface.
//! Its exports may be `async`, and a call waits without holding the
//! instance, so one instance runs several calls at once.

#![deny(unsafe_code)]

// The macros' expansions name the SDK `::noxerve`, also in its own tests.
#[cfg(test)]
extern crate self as noxerve;

pub mod algebra;
mod call;
pub mod callables;
pub mod calls;
mod draws;
mod gather;
mod join;
pub mod law;
pub mod log;
mod payload;
mod state;
pub mod storage;
pub mod value;
mod view;

pub use algebra::{CommutativeMonoid, Lattice, Monoid};
pub use bindings::noxerve::platform0_1_0::peer::CallerInfo as Caller;
/// Why a call, or a function, failed: level 2's `call.failure`. A call
/// that ends by its deadline, or whose caller's call was cancelled, fails
/// with [`Error::Cancelled`]: no case is a timeout.
///
/// A call ends in one of three ways, and its caller can tell which.
///
/// * `Ok` says that it ran, once, and holds its answer.
/// * A failure that is not unknown is every case but the two below
///   ([`Error::is_unknown`] is false). NoXerve refuses a call before it
///   runs with `NotFound`, `Denied` (authority), `Invalid`, `Refused` (a
///   limit, of this worker or of the worker the call went to), `Cycle` or
///   `ReadOnly`, and such a refusal took no effect.
///   `Remote` is the function's own failure, made with [`bail!`]. But a
///   function passes a failure up with `?` in the kind it came with, so
///   every one of these kinds may also come from a function that changes
///   something, after changes it made, and the caller cannot tell the two
///   apart. Today, then, only a failure of a function that reads says that
///   nothing happened. That a failure that is not unknown always means
///   nothing changed, with a run that attempted a change and then failed
///   reported as unknown, is planned.
/// * An unknown outcome is `Unavailable` or `Cancelled`
///   ([`Error::is_unknown`] is true). The call may or may not have taken
///   effect. NoXerve has already sent it again as far as its law allows.
///   A call that changes something is not sent again today, and must not
///   be sent again blindly; once NoXerve derives effect keys, every copy
///   carries the same key and the same call sent again is safe.
///
/// `ReadOnly` is the refusal, by this worker's host, of a call, an
/// invocation or a gather that would change something from a call that
/// reads. Every run would meet it, so it is never sent again. The same
/// refusal made on another worker, and passed up by a function there, comes
/// back as `Invalid` with a text that starts `read-only:`, and so do the
/// refusals of level 1's `state` and `hold`, which a level-2 service still
/// imports. A file written in a call that reads fails with the file
/// system's own `read-only` error.
pub use bindings::noxerve::platform1_2_0::call::Failure as Error;
pub use call::{Broadcast, Call, Function};
pub use draws::{Draws, seeded};
pub use gather::{Gather, Ordered, Reduce, Unordered};
pub use noxerve_datatype::{CallableIndex, Value};
pub use noxerve_sdk_macros::{laws, service};
pub use platform::types::{Callable, Payload, WorkerId};
pub use state::State;
pub use view::View;

/// The files a service sees: the fixed folders of [`layout::guest`].
pub mod layout {
    pub use noxerve_layout::{Error, guest};
}

/// Bindings for the platform imports of level 2's world,
/// `service-worker@1.2.0`: level 1's interfaces that it keeps, and
/// `values` and `call`. The exports (`lifecycle`, `callables`, both of
/// level 2) are generated in each service by [`service`], which
/// implements them with this crate.
#[allow(unsafe_code, missing_docs, clippy::all)]
mod bindings {
    wit_bindgen::generate!({
        inline: "
            package noxerve:sdk;
            world imports {
                import noxerve:platform/group@0.1.0;
                import noxerve:platform/peer@0.1.0;
                import noxerve:platform/state@0.1.0;
                import noxerve:platform/hold@0.1.0;
                import noxerve:platform/log@0.1.0;
                import noxerve:platform/dynamic@0.1.0;
                import noxerve:platform/manage@0.1.0;
                import noxerve:platform/values@1.2.0;
                import noxerve:platform/call@1.2.0;
            }
        ",
        path: ["../../wit", "../../wit/level-2"],
        generate_all,
    });
}

/// The `noxerve:platform` interfaces a worker imports, as generated by
/// wit-bindgen: `types`, `group` and `log`. Calls go through typed calls
/// and [`Function`] handles instead of the raw `call` and `peer` imports,
/// so that each carries its callee's law, and state and holds through
/// [`State`] and [`interim::hold`], so that a function that reads cannot
/// write.
pub mod platform {
    pub use crate::bindings::noxerve::platform0_1_0::{group, log, types};
}

impl Error {
    /// Whether the call may or may not have taken effect, as the wire says
    /// it. That is `Unavailable`, when no worker answered after the
    /// repetitions its law allows, or `Cancelled`, when it ended by its
    /// deadline or with its caller. Today a `Remote` failure of a function
    /// that changes something may also follow changes it made; that every
    /// other failure says it did not take effect is planned.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Error::Unavailable(_) | Error::Cancelled)
    }
}

/// Lets `?` take the error of one of level 1's interfaces, which level 2
/// keeps (`state`, `hold`, a callable's `call`), into a function that
/// returns an [`Error`]. Level 1's `timeout` is level 2's `cancelled`: a
/// call ends by its deadline.
impl From<platform::types::Error> for Error {
    fn from(e: platform::types::Error) -> Error {
        use platform::types::Error as One;
        match e {
            One::NotFound(m) => Error::NotFound(m),
            One::Unavailable(m) => Error::Unavailable(m),
            One::Denied(m) => Error::Denied(m),
            One::Invalid(m) => Error::Invalid(m),
            One::Timeout => Error::Cancelled,
            One::Remote(m) => Error::Remote(m),
        }
    }
}

/// An [`Error`] as level 1's error, for code that still gives one. The
/// cases level 1 lacks become the nearest it has. A refusal and a cycle
/// are `unavailable`, with a text that says which, as the host gives a
/// refusal to level 1 too.
impl From<Error> for platform::types::Error {
    fn from(e: Error) -> platform::types::Error {
        use platform::types::Error as One;
        match e {
            Error::NotFound(m) => One::NotFound(m),
            Error::Unavailable(m) => One::Unavailable(m),
            Error::Denied(m) => One::Denied(m),
            Error::Invalid(m) => One::Invalid(m),
            Error::Remote(m) => One::Remote(m),
            Error::Cancelled => One::Timeout,
            Error::Refused(m) => One::Unavailable(format!("refused: {m}")),
            Error::Cycle(path) => One::Unavailable(format!("cycle: {}", path.join(" -> "))),
            // The host's refusal of a change in a call that reads is
            // definite, so it stays `invalid` and is never sent again.
            Error::ReadOnly(m) => One::Invalid(m),
        }
    }
}

/// Holds, until keyed objects take their place. This module goes away
/// once keyed objects exist, since a service that needs one live owner per
/// key will declare a keyed object instead, and NoXerve will keep the hold per
/// key under it. Only a service whose manifest keeps a `[laws]` table and
/// whose `Guest` is written by hand uses it; the attribute form has no
/// holds.
pub mod interim {
    /// Holds declared in the manifest under `[holds.<name>]`. A hold has at
    /// most one holder per epoch, and a certificate of the voters' signed
    /// votes with every token.
    ///
    /// A service opens one with `<its struct>::holding(name, key)`, which
    /// `#[noxerve::service]` gives a service whose laws are in `[laws]`.
    /// A service whose laws are in its code has no holds, so a function
    /// that takes `&self` cannot take one.
    ///
    /// ```ignore
    /// let leader = Hello::holding("leader", None)?;
    /// if let Ok(token) = leader.try_acquire() {
    ///     // Act only under the token; send `token.stamp()` and
    ///     // `token.certificate()` with every effect.
    ///     leader.release(&token)?;
    /// }
    /// ```
    ///
    /// A hold declared with `assign = "runtime"` is kept by the runtime
    /// library on one worker at a time. Its service exports
    /// `noxerve:platform/holds` next to its world, and implements
    /// [`Holds`] to hear when its worker holds it and when it lost it.
    pub mod hold {
        use crate::Error;
        use crate::bindings::noxerve::platform0_1_0::hold as raw;
        pub use raw::{Refusal, Stamp, Token, VoterSet};

        /// A hold declared as `[holds.<name>]`, or one instance of a hold
        /// declared per key.
        #[derive(Debug)]
        pub struct Holding(raw::Holding);

        impl Holding {
            /// Opens the hold `name`, of the instance `key` for a hold
            /// declared per key. Used by the code `#[noxerve::service]`
            /// generates; code that calls it by hand bypasses the rule
            /// that only a service whose laws are in `[laws]` has holds.
            #[doc(hidden)]
            pub fn __open(name: &str, key: Option<&[u8]>) -> Result<Holding, Error> {
                Ok(Holding(raw::Holding::open(name, key)?))
            }

            /// Contends until this worker holds it. The worker runs no other
            /// call while it waits, so a worker that must keep serving uses
            /// [`try_acquire`](Holding::try_acquire).
            pub fn acquire(&self) -> Result<Token, Error> {
                Ok(self.0.acquire()?)
            }

            /// Gets the hold if it is free, or is refused with the reason.
            pub fn try_acquire(&self) -> Result<Token, Refusal> {
                self.0.try_acquire()
            }

            /// This worker's token, if it holds the hold. Sends no message.
            pub fn held(&self) -> Option<Token> {
                self.0.held()
            }

            /// Asks a majority of the voters whether the epoch is still
            /// this worker's, and gives the token if it is.
            pub fn confirm(&self) -> Result<Token, Error> {
                Ok(self.0.confirm()?)
            }

            /// Releases the hold, if `token` is the one this worker holds.
            pub fn release(&self, token: &Token) -> Result<(), Error> {
                Ok(self.0.release(token)?)
            }

            /// Hands the hold on to the next live candidate of its
            /// succession order, with no gap and no overlap.
            pub fn handover(&self, token: &Token) -> Result<(), Error> {
                Ok(self.0.handover(token)?)
            }

            /// The pinned voters, once this worker knows all their keys.
            pub fn voters(&self) -> Option<VoterSet> {
                self.0.voters()
            }
        }
    }

    /// What a worker hears about the holds the runtime library assigns
    /// (`assign = "runtime"`), for a service whose world exports
    /// `noxerve:platform/holds`. Both hooks have defaults.
    pub trait Holds {
        /// This worker holds `name` under `token` (of the instance `key`,
        /// for a hold declared per key). Keep it short, since the worker runs
        /// no call meanwhile.
        fn held(name: String, key: Option<Vec<u8>>, token: hold::Token) {
            let _ = (name, key, token);
        }

        /// This worker no longer holds `name` under `token`, and acts no
        /// more under it.
        fn lost(name: String, key: Option<Vec<u8>>, token: hold::Token) {
            let _ = (name, key, token);
        }
    }
}

/// The kernel interfaces of `noxerve:platform/kernel-worker`, as generated
/// by wit-bindgen, for a service in kernel mode: one whose world includes
/// `kernel-worker`, whose manifest declares `[service] mode = "kernel"`,
/// and whose host granted it kernel mode. Anywhere else a component that
/// uses them does not pack, install or start.
///
/// * [`dynamic`](kernel::dynamic): the root cluster's services, their
///   descriptions, and calls to any of their functions by name. The
///   callee's law for the function decides whether the runtime library
///   sends a call again; the call ends by the runtime library's deadline.
/// * [`Manage`](kernel::Manage): the service management contract, which
///   the root cluster's service manager implements. `status` and `logs`
///   read, and `start`, `stop`, `apply` and `rollback` change the
///   deployment. A function opens it with `self.manage()`, with its own
///   grade, so a change in a function that takes `&self` does not
///   compile. A service whose laws are in its manifest opens it with
///   `Service::manage()`.
///
/// Whatever the form or the language, the host refuses a change, and a
/// call by `dynamic` of a function that is not read-only, in a call whose
/// law is read-only.
pub mod kernel {
    use core::marker::PhantomData;

    use crate::Error;
    use crate::bindings::noxerve::platform0_1_0::manage as raw;
    use crate::law::{Changes, Law, MayChange};

    pub use crate::bindings::noxerve::platform0_1_0::dynamic;
    pub use raw::{
        Bounds, Deployment, LogPart, Output, ServiceStatus, Wanted, WorkerState, WorkerStatus,
    };

    /// The service management contract, with the grade `G` of the
    /// function that opened it.
    #[derive(Debug, Clone, Copy)]
    pub struct Manage<G: Law = Changes> {
        grade: PhantomData<fn() -> G>,
    }

    impl<G: Law> Manage<G> {
        /// Opens the contract with the grade `G`. Used by the code
        /// `#[noxerve::service]` generates, which gives each function its
        /// own grade.
        #[doc(hidden)]
        pub fn __open() -> Self {
            Manage { grade: PhantomData }
        }

        /// The deployment, with its services, their workers, and the nodes that
        /// did not answer.
        pub fn status(&self) -> Result<Deployment, Error> {
            Ok(raw::status()?)
        }

        /// The logs of `service`, from `cursor` on, and the cursor to ask
        /// from next time.
        pub fn logs(&self, service: &str, cursor: &str) -> Result<Output, Error> {
            Ok(raw::logs(service, cursor)?)
        }

        /// Starts `service` within `bounds`, and gives the new generation.
        pub fn start(&self, service: &str, bounds: Bounds) -> Result<u64, Error>
        where
            G: MayChange,
        {
            Ok(raw::start(service, bounds)?)
        }

        /// Stops `service`, and gives the new generation.
        pub fn stop(&self, service: &str) -> Result<u64, Error>
        where
            G: MayChange,
        {
            Ok(raw::stop(service)?)
        }

        /// Makes the deployment the services `wanted`, and gives the new
        /// generation.
        pub fn apply(&self, wanted: &[Wanted]) -> Result<u64, Error>
        where
            G: MayChange,
        {
            Ok(raw::apply(wanted)?)
        }

        /// Goes back to the generation before the last change, and gives
        /// the new generation.
        pub fn rollback(&self) -> Result<u64, Error>
        where
            G: MayChange,
        {
            Ok(raw::rollback()?)
        }
    }
}

/// The hooks a service may give its platform `lifecycle` export. Both have
/// defaults, so `impl noxerve::Service for MyService {}` is enough.
pub trait Service {
    /// Called when this worker starts, and again in each new instance the
    /// worker makes in place of one that ended, so it must be safe to run
    /// again. It may be `async fn start()`, and wait on calls; those have
    /// no deadline to inherit, so each states one with `.within(d)`. Keep
    /// it short: an update waits for new workers to start.
    fn start() -> impl core::future::Future<Output = Result<(), Error>> {
        async { Ok(()) }
    }

    /// Called before this worker is stopped. It does not wait, so it
    /// makes no call.
    fn stop() {}
}

/// This worker's id, for logs and status. No call takes a worker id. A
/// service reaches other workers by key, by load or all at once (rule G1).
pub fn my_id() -> WorkerId {
    platform::group::my_id()
}

/// The workers of this service in the current view, this one included,
/// for logs and status. The view changes, and no call takes a worker id
/// (rule G1).
pub fn peers() -> Vec<WorkerId> {
    platform::group::peers()
}

/// Who made the call this worker is running, as the caller's credential
/// says: the runtime library checked the credential against the
/// root cluster's trust set, and that the caller may call the function,
/// before the function ran. `None` for a caller without a credential, in
/// `start` and `stop`, and in a callable, which needs no credential. The
/// calls the function makes, to other workers and in kernel mode to other
/// services, carry the same caller.
pub fn caller() -> Option<Caller> {
    bindings::noxerve::platform0_1_0::peer::caller()
}

/// What a service's function returns: its value, or an [`Error`]. An
/// exported function that returns it has the WIT result `result<T, error>`.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Returns from a function with its own refusal, formatted as `format!`
/// does. The caller gets [`Error::Remote`] with the message.
///
/// ```ignore
/// if seats > left {
///     noxerve::bail!("only {left} seats left");
/// }
/// ```
#[macro_export]
macro_rules! bail {
    ($($message:tt)+) => {
        return ::core::result::Result::Err(::core::convert::Into::into(
            $crate::Error::Remote(::std::format!($($message)+)),
        ))
    };
}

/// Runs a fixed number of tasks at once, each a call or any other future
/// of a `Result`, under the law of a spread: the first failure ends the
/// group, and the tasks still running are dropped, which cancels their
/// calls. Gives a future of the tuple of their results, at most 12.
///
/// ```ignore
/// let (price, stock) = noxerve::join!(self.price(item.clone()), self.stock(item)).await?;
/// ```
#[macro_export]
macro_rules! join {
    ($($task:expr),+ $(,)?) => {
        async {
            let mut __tasks = ($($crate::__private::Slot::new($task),)+);
            ::core::future::poll_fn(|cx| $crate::__private::Join::poll_all(&mut __tasks, cx))
                .await?;
            ::core::result::Result::Ok::<_, $crate::Error>(
                $crate::__private::Join::take(__tasks),
            )
        }
    };
}

/// What a service usually needs in scope: `use noxerve::prelude::*;`.
pub mod prelude {
    pub use crate::algebra::{Max, Min, SetUnion, Sum};
    pub use crate::calls::{FloatSum, Spread};
    pub use crate::{Callable, Error, Result, View, bail, debug, error, info, join, seeded, trace};
}

/// Used by the code that [`service`] and [`laws`] generate. Not a stable
/// API.
#[doc(hidden)]
pub mod __private {
    pub use crate::join::{Join, Slot};
    pub use wit_bindgen;

    /// The platform interfaces, of both versions, under one module, as
    /// the bindings of a service map them.
    pub mod platform {
        pub use crate::bindings::noxerve::platform0_1_0::{
            dynamic, group, hold, log, manage, peer, state, types,
        };
        pub use crate::bindings::noxerve::platform1_2_0::{call, values};
    }

    use crate::Function;
    use crate::law::Law;

    /// The call a service's view borrows: made by the generated export
    /// for each call, and dropped when the call returns, so that the view,
    /// and whatever borrows it, cannot be kept past the call.
    #[derive(Debug)]
    pub struct CallScope(());

    impl CallScope {
        /// The scope of a call that starts.
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            CallScope(())
        }
    }

    /// Runs the future of a hook that cannot wait, `stop`, to its end: it
    /// must be ready at once. A synchronous export cannot wait on an
    /// import, so a `stop` that makes a call stops the instance.
    pub fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(out) => out,
            core::task::Poll::Pending => {
                panic!("`stop` waited; it does not wait, so it makes no call")
            }
        }
    }

    /// A function handle, as `#[noxerve::service]` generates them from
    /// `[laws]`.
    pub const fn function<L: Law>(name: &'static str) -> Function<L> {
        Function::new(name)
    }

    /// The combiner's laws were declared with `#[noxerve::laws(...)]`, which
    /// tests them, or hold by construction.
    #[diagnostic::on_unimplemented(
        message = "the laws of `{Self}` are not declared",
        label = "a combiner's laws are declared with `#[noxerve::laws(...)]`, which also tests them",
        note = "or build the combiner from `Max`, `Min`, `Sum`, `SetUnion`, `MapUnion` and tuples of them"
    )]
    pub trait Declared {}

    /// Nothing implements it: declared state has no read-modify-write.
    #[diagnostic::on_unimplemented(
        message = "declared state has no read-modify-write `update`",
        label = "a value read, changed and written back loses concurrent writes, and a retry applies the change twice",
        note = "rule S2: `put` a whole value, or keep parts under separate keys; compare-and-set on a `register` is planned"
    )]
    pub trait ReadModifyWrite {}
}
