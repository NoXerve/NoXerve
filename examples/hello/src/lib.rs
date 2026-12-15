//! A minimal NoXerve service, declared in `wit/hello.wit`.
//!
//! * `echo` and `whoami` are plain typed functions.
//! * `session` is a Session: an activity opens one with a name, and the
//!   service keeps per-connection state (a greeting counter) until the
//!   activity drops its handle. Each name is also recorded in `visitors`,
//!   the replicated map declared in `manifest.toml`.
//! * `greeter` returns an untyped *callable*: a function of this worker that
//!   the caller can keep, pass to other workers or store in replicated state,
//!   and invoke later. Every invocation is routed back here, to
//!   `callables.invoke`.

wit_bindgen::generate!({
    world: "example:hello/service",
    path: ["../../wit", "wit"],
    generate_all,
});

use std::cell::Cell;

use exports::example::hello::greet::{Callable, Guest as Greet, GuestSession, WhoamiInfo};
use exports::noxerve::platform::{callables::Guest as Callables, lifecycle::Guest as Lifecycle};
use noxerve::platform::log::{Level, write as log};
use noxerve::platform::node;
use noxerve::platform::state::Store;
use noxerve::platform::types::{Error, Payload};
use noxerve_datatype::Value;

const GREETER: u64 = 1;

struct Hello;

impl Lifecycle for Hello {
    fn start() -> Result<(), Error> {
        log(
            Level::Info,
            &format!("hello: worker {} started", node::my_id()),
        );
        Ok(())
    }

    fn stop() {
        log(Level::Info, "hello: stopping");
    }
}

impl Greet for Hello {
    type Session = Session;

    fn echo(text: String) -> String {
        text
    }

    fn whoami() -> WhoamiInfo {
        WhoamiInfo {
            worker: node::my_id(),
            peers: node::peers(),
        }
    }

    fn greeter() -> Callable {
        Callable::new(GREETER)
    }
}

/// One open session. Dropped when the activity drops its handle.
struct Session {
    name: String,
    count: Cell<u32>,
}

impl GuestSession for Session {
    fn new(name: String) -> Result<Self, String> {
        if name.is_empty() {
            return Err("a session needs a name".into());
        }
        let visitors = Store::open("visitors").map_err(|e| format!("{e:?}"))?;
        visitors
            .put(name.as_bytes(), encode(&Value::Int(node::my_id() as i64))?)
            .map_err(|e| format!("{e:?}"))?;
        Ok(Session {
            name,
            count: Cell::new(0),
        })
    }

    fn greet(&self) -> String {
        self.count.set(self.count.get() + 1);
        format!("hello, {}, from worker {}", self.name, node::my_id())
    }

    fn count(&self) -> u32 {
        self.count.get()
    }
}

impl Callables for Hello {
    fn invoke(local_id: u64, _args: Payload) -> Result<Payload, Error> {
        match local_id {
            GREETER => encode(&Value::Text(format!("hello from worker {}", node::my_id())))
                .map_err(Error::Remote),
            _ => Err(Error::NotFound(format!("no callable {local_id}"))),
        }
    }

    fn drop(_local_id: u64) {}
}

/// Encodes a NoxDataType value that holds no callables.
fn encode(value: &Value) -> Result<Payload, String> {
    let p =
        noxerve_datatype::Payload::<Callable>::encode(value, vec![]).map_err(|e| e.to_string())?;
    Ok(Payload {
        data: p.data,
        callables: p.callables,
    })
}

export!(Hello);
