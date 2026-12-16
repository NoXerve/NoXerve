//! A minimal NoXerve service, declared in `wit/hello.wit`.
//!
//! * `echo` and `whoami` are plain typed functions.
//! * `session` is a Session: a client opens one with a name, and the
//!   service keeps per-connection state (a greeting counter) until the
//!   client drops its handle. Each name is also recorded in `visitors`,
//!   the replicated map declared in `manifest.toml`.
//! * `greeter` returns an untyped *callable*: a function of this worker that
//!   the caller can keep, pass to other workers or store in replicated state,
//!   and invoke later. Every invocation is routed back here.
//! * `seen` reads `visitors`, whichever worker wrote it.
//! * `relay` gets another worker's greeter with a call to that worker, and
//!   invokes it from this worker.
//!
//! Every function declares its law in `[laws]` of `manifest.toml`. The
//! `service!` macro refuses to compile the service if one is missing, and
//! generates `functions::greet::*`, a handle per function typed by its
//! law: `relay` may retry `GREETER`, which is `idempotent`, but could not
//! retry a `once` function.

use std::cell::Cell;
use std::time::Duration;

use exports::example::hello::greet::{Guest, GuestSession, WhoamiInfo};
use noxerve::{Callable, Error, Payload, State, Value, WorkerId, info, my_id};

noxerve::service!(Hello);

struct Hello;

impl noxerve::Service for Hello {
    fn start() -> Result<(), Error> {
        info!("hello: worker {} started", my_id());
        Ok(())
    }

    fn stop() {
        info!("hello: stopping");
    }
}

impl Guest for Hello {
    type Session = Session;

    fn echo(text: String) -> String {
        text
    }

    fn whoami() -> WhoamiInfo {
        WhoamiInfo {
            worker: my_id(),
            peers: noxerve::peers(),
        }
    }

    fn greeter() -> Callable {
        noxerve::callables::new(|_args| {
            Payload::encode(&Value::Text(format!("hello from worker {}", my_id())))
        })
    }

    fn seen(name: String) -> Option<WorkerId> {
        match State::open("visitors").and_then(|v| v.get(&name)) {
            Ok(Some(Value::Int(worker))) => Some(worker as WorkerId),
            _ => None,
        }
    }

    fn relay(worker: WorkerId) -> Result<String, String> {
        // A call's arguments are a list, one value per parameter.
        let none = Payload::encode(&Value::List(Vec::new()))?;
        let reply = functions::greet::GREETER
            .call(worker, none)
            .within(Duration::from_secs(5))
            .retry(1)
            .send()?;
        let Some(greeter) = reply.callables.first() else {
            return Err(format!("worker {worker} returned no callable"));
        };
        let greeting = noxerve::callables::call(greeter, Payload::encode(&Value::Null)?)?;
        match greeting.decode()? {
            Value::Text(text) => Ok(text),
            other => Err(format!("not a greeting: {other:?}")),
        }
    }
}

/// One open session. Dropped when the client drops its handle.
struct Session {
    name: String,
    count: Cell<u32>,
}

impl GuestSession for Session {
    fn new(name: String) -> Result<Self, String> {
        if name.is_empty() {
            return Err("a session needs a name".into());
        }
        State::open("visitors")?.put(&name, &Value::Int(my_id() as i64))?;
        Ok(Session {
            name,
            count: Cell::new(0),
        })
    }

    fn greet(&self) -> String {
        self.count.set(self.count.get() + 1);
        format!("hello, {}, from worker {}", self.name, my_id())
    }

    fn count(&self) -> u32 {
        self.count.get()
    }
}
