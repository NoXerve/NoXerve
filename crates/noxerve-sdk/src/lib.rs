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
//! * `functions::<interface>::<FUNCTION>`, generated for a service with a
//!   `[laws]` table: a [`Function`] handle per exported function, typed by
//!   its law, for calls to other workers of the service. Every call has a
//!   [`Deadline`]; only [`law::ReadOnly`] and [`law::Idempotent`]
//!   functions can be retried or hedged;
//! * [`scope`] and [`Gather`]: a task group, several calls that end by one
//!   deadline, and their answers, unordered;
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
//!   `state` and `log`. Calls to other workers go through [`Function`]
//!   handles only, so that each has a deadline and its law;
//! * [`kernel`]: the kernel interfaces, `dynamic` and `manage`, for a
//!   service in kernel mode only.
//!
//! The SDK has no way to name a node, or a worker to run a call or take a
//! hold. Placement is the runtime library's (rule G1).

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
pub mod law;
pub mod log;
mod payload;
mod scope;
mod state;
pub mod storage;
pub mod value;

pub use algebra::{CommutativeMonoid, Lattice, Monoid};
pub use bindings::noxerve::platform::peer::CallerInfo as Caller;
pub use call::{Broadcast, Call, Deadline, DeadlineState, Function, HasDeadline, NoDeadline};
pub use draws::{Draws, seeded};
pub use gather::{Gather, Ordered, Reduce, Unordered};
pub use noxerve_datatype::{CallableIndex, Value};
pub use noxerve_sdk_macros::{laws, service};
pub use platform::types::{Callable, Error, Payload, WorkerId};
pub use scope::{Scope, Task, scope};
pub use state::State;

/// The files a service sees: the fixed folders of [`layout::guest`].
pub mod layout {
    pub use noxerve_layout::{Error, guest};
}

/// Bindings for the platform imports. The exports (`lifecycle`,
/// `callables`) are generated in each service by [`service`], which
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
            }
        ",
        path: "../../wit",
        generate_all,
    });
}

/// The `noxerve:platform` interfaces a worker imports, as generated by
/// wit-bindgen: `types`, `group`, `state`, `hold` and `log`. The `peer`
/// import, whose calls carry no law, is reached through [`Function`]
/// handles instead, which give each call the program's deadline.
pub mod platform {
    pub use crate::bindings::noxerve::platform::{group, hold, log, state, types};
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
    pub use crate::bindings::noxerve::platform::hold::{Holding, Refusal, Stamp, Token, VoterSet};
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
    pub use crate::bindings::noxerve::platform::{dynamic, manage};
}

/// The hooks a service may give its platform `lifecycle` export. Both have
/// defaults, so `impl noxerve::Service for MyService {}` is enough.
pub trait Service {
    /// Called once when this worker starts. Keep it short: an update waits
    /// for new workers to start.
    fn start() -> Result<(), Error> {
        Ok(())
    }

    /// Called before this worker is stopped. Keep it short as well.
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
    bindings::noxerve::platform::peer::caller()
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

/// Runs a fixed number of tasks, each a call or any other future of a
/// `Result`, under the law of a spread: the first failure ends the group.
/// Gives a future of the tuple of their results.
///
/// ```ignore
/// let (price, stock) = noxerve::join!(self.price(item.clone()), self.stock(item)).await?;
/// ```
#[macro_export]
macro_rules! join {
    ($($task:expr),+ $(,)?) => {
        async {
            ::core::result::Result::Ok::<_, $crate::Error>((
                $(::core::future::IntoFuture::into_future($task).await?,)+
            ))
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
    pub use crate::bindings::noxerve::platform;
    pub use wit_bindgen;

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

    /// Runs an exported function's future to its end. Every host import
    /// completes before it returns, so the future is ready after one poll:
    /// tasks run one after another, which is one of the schedules a task
    /// group allows. A future that is still pending waits on something no
    /// call can end, and stops the call.
    pub fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(out) => out,
            core::task::Poll::Pending => panic!(
                "a service's function waited on something that is not a call to the host; \
                 in this version, only calls to the host end a wait"
            ),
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
