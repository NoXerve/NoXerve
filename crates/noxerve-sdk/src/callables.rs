//! Untyped callables: closures of this worker that anyone may hold and call.
//!
//! A callable handle names this worker and a local id. The node routes every
//! call of the handle back here, to the platform's `callables.invoke`, which
//! [`service!`](crate::service) implements with [`invoke`]: it runs the
//! closure registered under that id. When no handle to an id remains
//! anywhere, the node calls `callables.drop` and the closure is freed.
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
/// `callables.invoke`; [`service!`](crate::service) wires it up.
pub fn invoke(local_id: u64, args: Payload) -> Result<Payload, Error> {
    // Release the registry before calling: the closure may register more.
    let f = REGISTRY.with_borrow(|r| r.functions.get(&local_id).cloned());
    let f = f.ok_or_else(|| Error::NotFound(format!("no callable {local_id}")))?;
    f(args)
}

/// Frees the closure registered under `local_id`. This is the platform's
/// `callables.drop`, called when no handle to it remains anywhere;
/// [`service!`](crate::service) wires it up.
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
