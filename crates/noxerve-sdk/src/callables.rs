//! Untyped callables: closures of this worker that anyone may hold and call.
//!
//! A callable handle names this worker and a local id. The runtime library
//! routes every call of the handle back here, to level 2's async
//! `callables.invoke`, which [`#[noxerve::service]`](crate::service)
//! implements with [`invoke`]. That runs the closure registered under the
//! id. When no handle to an id remains anywhere, the host calls
//! `callables.drop` and the closure is freed.
//!
//! A closure is async, so it may make calls and invoke callables, and its
//! worker runs its other calls while it waits. Only the `async` before its
//! parameters and the `.await` after an invocation are new, and no type
//! needs naming.
//!
//! So two runs of one closure, or a closure and the call that invoked it,
//! may run at the same time in one worker, each going on while the other
//! waits. A closure that captures an `Rc<RefCell<_>>` and holds a mutable
//! borrow of it across an `.await` panics when another run borrows it,
//! and the panic traps the instance. Keep what runs share in NoXerve
//! state, or borrow it only between awaits, as rule 5 of the SDK's design
//! for many calls at once in one worker says.
//!
//! ```ignore
//! // Before, a closure that could not wait, and an invocation that held
//! // the worker until it returned.
//! let greeter = noxerve::callables::new(|_args| {
//!     noxerve::Payload::encode(&noxerve::Value::Text("hello".into()))
//! });
//! let answer = self.invoke(&greeter, args)?;
//!
//! // Now.
//! let greeter = noxerve::callables::new(async |_args| {
//!     noxerve::Payload::encode(&noxerve::Value::Text("hello".into()))
//! });
//! let answer = self.invoke(&greeter, args).await?;
//! ```
//!
//! A function that changes something calls a handle with
//! `self.invoke(&callable, args).await`, or `Service::invoke` in a service
//! whose laws are in its manifest. A callable runs under the law of the
//! call that minted it, and the types take the safe side, so a function
//! that reads calls none, and the host refuses one minted in a call that
//! changes something, whatever the form. The invocation gives up the
//! worker while it waits, so a handle to one of this worker's own
//! callables, or a callable that calls back into the call that invoked it,
//! runs as another call of this worker, under its own law, as on any other
//! worker.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use crate::__private::platform::call as host;
use crate::payload::{payload_from_wit, payload_to_wit};
use crate::{Callable, Error, Payload};

/// What a closure gives when it runs, which is its answer once it has
/// waited on what it calls.
type Running = Pin<Box<dyn Future<Output = Result<Payload, Error>>>>;

type Function = Rc<dyn Fn(Payload) -> Running>;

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
pub fn register(f: impl AsyncFn(Payload) -> Result<Payload, Error> + 'static) -> u64 {
    let f = Rc::new(f);
    let function: Function = Rc::new(move |args| -> Running {
        let f = f.clone();
        Box::pin(async move { (*f)(args).await })
    });
    REGISTRY.with_borrow_mut(|r| {
        r.last += 1;
        r.functions.insert(r.last, function);
        r.last
    })
}

/// A new handle to the callable registered under `local_id`.
pub fn handle(local_id: u64) -> Callable {
    Callable::new(local_id)
}

/// Registers `f` and returns a handle to it: [`register`], then [`handle`].
pub fn new(f: impl AsyncFn(Payload) -> Result<Payload, Error> + 'static) -> Callable {
    handle(register(f))
}

/// Runs the closure registered under `local_id`. This is the platform's
/// `callables.invoke`; [`#[noxerve::service]`](crate::service) wires it up.
pub async fn invoke(local_id: u64, args: Payload) -> Result<Payload, Error> {
    // Release the registry before running, since the closure may register
    // more.
    let f = REGISTRY.with_borrow(|r| r.functions.get(&local_id).cloned());
    let f = f.ok_or_else(|| Error::NotFound(format!("no callable {local_id}")))?;
    f(args).await
}

/// Calls `callable` with `args`, wherever it lives, this worker included,
/// and returns its result. Used by `self.invoke` and `Service::invoke`,
/// which the service macro generates; code that calls it by hand bypasses
/// a function's grade.
#[doc(hidden)]
pub async fn call(callable: &Callable, args: Payload) -> Result<Payload, Error> {
    let reply = host::invoke(callable, payload_to_wit(args)?, None).await?;
    payload_from_wit(reply)
}

/// [`invoke`] as level 2's export gives it, with the value its caller
/// passed and the value it answers. [`#[noxerve::service]`](crate::service) wires
/// it up.
#[doc(hidden)]
pub async fn invoke_value(
    local_id: u64,
    args: crate::__private::platform::values::Value,
) -> Result<crate::__private::platform::values::Value, Error> {
    let answer = invoke(local_id, payload_from_wit(args)?).await?;
    payload_to_wit(answer)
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

    /// The answer of a closure that waits on nothing.
    fn now<T>(f: impl Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match f.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(t) => t,
            std::task::Poll::Pending => panic!("the closure waited"),
        }
    }

    #[test]
    fn invoke_dispatches_by_id_until_dropped() {
        let one = register(async |_| Payload::encode(&Value::Int(1)));
        let echo = register(async |args| Ok(args));
        assert_eq!(echo, one + 1);

        let one_out = now(invoke(one, Payload::encode(&Value::Null).unwrap())).unwrap();
        assert_eq!(one_out.decode().unwrap(), Value::Int(1));
        let args = Payload::encode(&Value::Text("hi".into())).unwrap();
        assert_eq!(
            now(invoke(echo, args)).unwrap().decode().unwrap(),
            Value::Text("hi".into())
        );

        drop(one);
        assert!(matches!(
            now(invoke(one, Payload::encode(&Value::Null).unwrap())),
            Err(Error::NotFound(_))
        ));
        assert!(now(invoke(echo, Payload::encode(&Value::Null).unwrap())).is_ok());
    }

    #[test]
    fn a_closure_keeps_what_it_captured_across_its_runs() {
        let greeting = String::from("hello");
        let greet = register(async move |_| Payload::encode(&Value::Text(greeting.clone())));
        for _ in 0..2 {
            let out = now(invoke(greet, Payload::encode(&Value::Null).unwrap())).unwrap();
            assert_eq!(out.decode().unwrap(), Value::Text("hello".into()));
        }
    }

    #[test]
    fn a_callable_may_register_another() {
        let outer = register(async |_| {
            let inner = register(async |_| Payload::encode(&Value::Null));
            Payload::encode(&Value::Int(inner as i64))
        });
        let inner = now(invoke(outer, Payload::encode(&Value::Null).unwrap())).unwrap();
        let Value::Int(inner) = inner.decode().unwrap() else {
            panic!("not an id");
        };
        assert!(now(invoke(inner as u64, Payload::encode(&Value::Null).unwrap())).is_ok());
    }
}
