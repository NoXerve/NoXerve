//! The NoXerve SDK: write a NoXerve service in plain Rust.
//!
//! A service is a struct and an `impl`, each marked `#[noxerve::service]`.
//! Each exported function states its law above it:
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
//!     #[read_only]
//!     pub fn echo(&self, text: String) -> String {
//!         text
//!     }
//! }
//! ```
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
//! * [`State`]: declared replicated state, read and written as [`Value`]s;
//! * [`Payload::encode`] and [`Payload::decode`]: NoxDataType values in and
//!   out of the WIT `payload` record; and `?` turns an [`Error`] into the
//!   `String` error a service's own functions often return;
//! * [`storage`]: the fixed paths of the declared storage spaces;
//! * [`info!`], [`warn!`], [`error!`], [`debug!`], [`trace!`]: logging
//!   through the host;
//! * [`my_id`], [`peers`]: this worker and its group, for logs and
//!   status;
//! * [`caller`]: who made the call this worker is running, as the
//!   runtime library checked the caller's credential;
//! * [`platform`]: the raw `noxerve:platform` bindings of `types`, `group`,
//!   `state` and `log`. Calls to other workers go through typed calls and
//!   [`Function`] handles only, so that each carries its law;
//! * [`kernel`]: the kernel interfaces, `dynamic` and `manage`, for a
//!   service in kernel mode only.
//!
//! The SDK has no way to name a node, or a worker to run a call or take a
//! hold. Placement is the runtime library's (rule G1).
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

pub use algebra::{CommutativeMonoid, Lattice, Monoid};
pub use bindings::noxerve::platform0_1_0::peer::CallerInfo as Caller;
/// Why a call, or a function, failed: level 2's `call.failure`. A call
/// that ends by its deadline, or whose caller's call was cancelled, fails
/// with [`Error::Cancelled`]: no case is a timeout.
pub use bindings::noxerve::platform1_2_0::call::Failure as Error;
pub use call::{Broadcast, Call, Function};
pub use draws::{Draws, seeded};
pub use gather::{Gather, Ordered, Reduce, Unordered};
pub use noxerve_datatype::{CallableIndex, Value};
pub use noxerve_sdk_macros::{laws, service};
pub use platform::types::{Callable, Payload, WorkerId};
pub use state::State;

/// The files a service sees: the fixed folders of [`layout::guest`].
pub mod layout {
    pub use noxerve_layout::{Error, guest};
}

/// Bindings for the platform imports of level 2's world,
/// `service-worker@1.2.0`: level 1's interfaces that it keeps, and
/// `values` and `call`. The exports (`lifecycle`, `callables`) are
/// generated in each service by [`service`], which implements them with
/// this crate.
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
/// wit-bindgen: `types`, `group`, `state`, `hold` and `log`. Calls go
/// through typed calls and [`Function`] handles instead of the raw `call`
/// and `peer` imports, so that each carries its callee's law.
pub mod platform {
    pub use crate::bindings::noxerve::platform0_1_0::{group, hold, log, state, types};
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

/// An [`Error`] as level 1's error, for the exports level 2 keeps from
/// level 1 (`callables`): the cases level 1 lacks become the nearest it
/// has.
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
            Error::Fenced(token) => One::Denied(format!("fenced by token {token}")),
        }
    }
}

/// Holds declared in the manifest under `[holds.<name>]`: at most one
/// holder per epoch, and a certificate of the voters' signed votes with
/// every token.
///
/// ```ignore
/// let leader = noxerve::hold::Holding::open("leader", None)?;
/// if let Ok(token) = leader.try_acquire() {
///     // Act only under the token; send `token.stamp()` and
///     // `token.certificate()` with every effect.
///     leader.release(&token)?;
/// }
/// ```
///
/// A hold declared with `assign = "runtime"` is kept by the runtime
/// library on one worker at a time. Its service exports
/// `noxerve:platform/holds` next to its world, and implements [`Holds`]
/// to hear when its worker holds it and when it lost it.
pub mod hold {
    pub use crate::bindings::noxerve::platform0_1_0::hold::{
        Holding, Refusal, Stamp, Token, VoterSet,
    };
}

/// What a worker hears about the holds the runtime library assigns
/// (`assign = "runtime"`), for a service whose world exports
/// `noxerve:platform/holds`. Both hooks have defaults.
pub trait Holds {
    /// This worker holds `name` under `token` (of the instance `key`, for a
    /// hold declared per key). Keep it short: the worker runs no call
    /// meanwhile.
    fn held(name: String, key: Option<Vec<u8>>, token: hold::Token) {
        let _ = (name, key, token);
    }

    /// This worker no longer holds `name` under `token`, and acts no more
    /// under it.
    fn lost(name: String, key: Option<Vec<u8>>, token: hold::Token) {
        let _ = (name, key, token);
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
/// * [`manage`](kernel::manage): the service management contract, which
///   the root cluster's service manager implements: `status`, `start`,
///   `stop`, `apply`, `rollback` and `logs`.
pub mod kernel {
    pub use crate::bindings::noxerve::platform0_1_0::{dynamic, manage};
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
    pub use crate::{Callable, Error, Result, bail, debug, error, info, join, seeded, trace};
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
