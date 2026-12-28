//! Untyped callables: closures of this worker that anyone may hold and call.
//!
//! A callable handle names this worker and a local id. The runtime library
//! routes every
//! call of the handle back here, to the platform's `callables.invoke`, which
//! [`#[noxerve::service]`](crate::service) implements with [`invoke`]: it runs the
//! closure registered under that id. When no handle to an id remains
//! anywhere, the host calls `callables.drop` and the closure is freed.
//!
//! A function that changes something calls a handle with
//! `self.invoke(&callable, args)`, or `Service::invoke` in a service whose
//! laws are in its manifest. A callable runs under the law of the call
//! that minted it, and the types take the safe side, so a function that
//! reads calls none, and the host refuses one minted in a call that
//! changes something, whatever the form. A
//! handle may name one of this worker's own callables, for instance one
//! read back from declared state. The host cannot run such a call, because
//! a component cannot be entered again while it is running, so the SDK
//! runs the closure here instead. It runs there under the law of the call
//! that runs now, so the host hands it over only when that law is the one
//! the callable was minted with, and refuses a call that changes something
//! the call of one of its own callables minted in a call that reads.
//!
//! ```ignore
//! fn greeter() -> noxerve::Callable {
//!     noxerve::callables::new(|_args| {
//!         noxerve::Payload::encode(&noxerve::Value::Text("hello".into()))
//!     })
//! }
//! ```

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::{Callable, Error, Payload};

type Function = Rc<dyn Fn(Payload) -> Result<Payload, Error>>;

/// The closures this worker handed out, by local id. A worker is single
/// threaded, so one registry per thread is the registry.
#[derive(Default)]
struct Registry {
    last: u64,
    functions: BTreeMap<u64, Function>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
}

/// Registers `f` and returns its local id. Ids start at 1 and are never
/// reused.
pub fn register(f: impl Fn(Payload) -> Result<Payload, Error> + 'static) -> u64 {
    REGISTRY.with_borrow_mut(|r| {
        r.last += 1;
        r.functions.insert(r.last, Rc::new(f));
        r.last
    })
}

/// A new handle to the callable registered under `local_id`.
pub fn handle(local_id: u64) -> Callable {
    Callable::new(local_id)
}

/// Registers `f` and returns a handle to it: [`register`], then [`handle`].
pub fn new(f: impl Fn(Payload) -> Result<Payload, Error> + 'static) -> Callable {
    handle(register(f))
}

/// Runs the closure registered under `local_id`. This is the platform's
/// `callables.invoke`; [`#[noxerve::service]`](crate::service) wires it up.
pub fn invoke(local_id: u64, args: Payload) -> Result<Payload, Error> {
    // Release the registry before calling: the closure may register more.
    let f = REGISTRY.with_borrow(|r| r.functions.get(&local_id).cloned());
    let f = f.ok_or_else(|| Error::NotFound(format!("no callable {local_id}")))?;
    f(args)
}

/// How the host answers a call of one of this worker's own callables: the
/// error `invalid("own-callable:<local-id>")`. The runtime library defines
/// it as
/// `noxerve_runtime::host::OWN_CALLABLE`.
const OWN_CALLABLE: &str = "own-callable:";

/// Calls `callable` with `args`, wherever it lives, and returns its result.
/// Used by `self.invoke` and `Service::invoke`, which the service macro
/// generates; code that calls it by hand bypasses a function's grade.
///
/// If the callable belongs to this worker, its closure runs here, directly.
/// Such a call cannot pass callables in `args`: the host refuses it.
#[doc(hidden)]
pub fn call(callable: &Callable, args: Payload) -> Result<Payload, Error> {
    call_through(args, |args| callable.call(args).map_err(Error::from))
}

/// [`call`], with the host's `callable.call` as `host`.
fn call_through(
    args: Payload,
    host: impl FnOnce(Payload) -> Result<Payload, Error>,
) -> Result<Payload, Error> {
    // Keep the data: the call moves `args` to the host.
    let data = args.callables.is_empty().then(|| args.data.clone());
    match host(args) {
        Err(Error::Invalid(message)) => match (own_callable(&message), data) {
            (Some(local_id), Some(data)) => invoke(
                local_id,
                Payload {
                    data,
                    callables: Vec::new(),
                },
            ),
            _ => Err(Error::Invalid(message)),
        },
        other => other,
    }
}

/// The local id in the host's answer for an own callable.
fn own_callable(message: &str) -> Option<u64> {
    message.strip_prefix(OWN_CALLABLE)?.parse().ok()
}

/// Frees the closure registered under `local_id`. This is the platform's
/// `callables.drop`, called when no handle to it remains anywhere;
/// [`#[noxerve::service]`](crate::service) wires it up.
pub fn drop(local_id: u64) {
    let f = REGISTRY.with_borrow_mut(|r| r.functions.remove(&local_id));
    // Dropped here, outside the borrow: dropping captured values may
    // drop handles, and with them other callables.
    std::mem::drop(f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;

    #[test]
    fn invoke_dispatches_by_id_until_dropped() {
        let one = register(|_| Payload::encode(&Value::Int(1)));
        let echo = register(Ok);
        assert_eq!(echo, one + 1);

        let one_out = invoke(one, Payload::encode(&Value::Null).unwrap()).unwrap();
        assert_eq!(one_out.decode().unwrap(), Value::Int(1));
        let args = Payload::encode(&Value::Text("hi".into())).unwrap();
        assert_eq!(
            invoke(echo, args).unwrap().decode().unwrap(),
            Value::Text("hi".into())
        );

        drop(one);
        assert!(matches!(
            invoke(one, Payload::encode(&Value::Null).unwrap()),
            Err(Error::NotFound(_))
        ));
        assert!(invoke(echo, Payload::encode(&Value::Null).unwrap()).is_ok());
    }

    #[test]
    fn own_callables_run_here() {
        let double = register(|args| match args.decode()? {
            Value::Int(n) => Payload::encode(&Value::Int(2 * n)),
            _ => Err(Error::Invalid("not a number".into())),
        });
        // The host answers that the callable is this worker's own.
        let host = |_| Err(Error::Invalid(format!("{OWN_CALLABLE}{double}")));
        let out = call_through(Payload::encode(&Value::Int(21)).unwrap(), host).unwrap();
        assert_eq!(out.decode().unwrap(), Value::Int(42));

        // Any other answer is the result.
        let remote = |_| Payload::encode(&Value::Text("remote".into()));
        let out = call_through(Payload::encode(&Value::Null).unwrap(), remote).unwrap();
        assert_eq!(out.decode().unwrap(), Value::Text("remote".into()));
        let refused = |_| Err(Error::Invalid("something else".into()));
        assert!(matches!(
            call_through(Payload::encode(&Value::Null).unwrap(), refused),
            Err(Error::Invalid(m)) if m == "something else"
        ));
        assert_eq!(own_callable("own-callable:x"), None);
    }

    #[test]
    fn a_callable_may_register_another() {
        let outer = register(|_| {
            let inner = register(|_| Payload::encode(&Value::Null));
            Payload::encode(&Value::Int(inner as i64))
        });
        let inner = invoke(outer, Payload::encode(&Value::Null).unwrap()).unwrap();
        let Value::Int(inner) = inner.decode().unwrap() else {
            panic!("not an id");
        };
        assert!(invoke(inner as u64, Payload::encode(&Value::Null).unwrap()).is_ok());
    }
}
