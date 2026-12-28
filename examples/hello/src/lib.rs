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
//! * `relay` gets the greeter of the other worker responsible for a key,
//!   with a call by key, and invokes it from this worker. The runtime
//!   library picks that worker; no call names one.
//! * `leader` says whether this worker holds `leader`, a hold the runtime
//!   library assigns and announces through the `holds` export; `take-turn`
//!   and `end-turn` contend for `turn`, a hold declared in the manifest.
//!
//! Every function declares its law in `[laws]` of `manifest.toml`. The
//! `#[noxerve::service]` attribute on `Hello` refuses to compile the
//! service if one is missing, and generates `functions::greet::*`, a
//! handle per function typed by its law. NoXerve sends `relay`'s call of
//! `GREETER` again, to another worker, only because `greeter` is
//! `idempotent`; no call sets a retry or a time. `relay` is an `async`
//! export: it waits on its call without holding the instance, and its call
//! ends by the deadline of the call `relay` runs for.

use std::cell::{Cell, RefCell};

use exports::example::hello::greet::{Guest, GuestSession, Tenure, WhoamiInfo};
use noxerve::interim::hold::Token;
use noxerve::{Callable, Error, Payload, Value, WorkerId, info, my_id};

#[noxerve::service]
struct Hello;

impl noxerve::Service for Hello {
    async fn start() -> Result<(), Error> {
        info!("hello: worker {} started", my_id());
        Ok(())
    }

    fn stop() {
        info!("hello: stopping");
    }
}

thread_local! {
    /// The tenure of `leader` this worker holds, as the runtime library
    /// last said.
    static LEADER: RefCell<Option<Tenure>> = const { RefCell::new(None) };
}

fn tenure(token: &Token) -> Tenure {
    let stamp = token.stamp();
    Tenure {
        epoch: stamp.epoch,
        sequence: stamp.sequence,
        holder: token.holder(),
        certificate: token.certificate(),
    }
}

impl noxerve::interim::Holds for Hello {
    fn held(name: String, _key: Option<Vec<u8>>, token: Token) {
        info!("hello: holds {name} in epoch {}", token.stamp().epoch);
        LEADER.with(|l| *l.borrow_mut() = Some(tenure(&token)));
    }

    fn lost(name: String, _key: Option<Vec<u8>>, token: Token) {
        info!("hello: lost {name} in epoch {}", token.stamp().epoch);
        LEADER.with(|l| {
            let mut l = l.borrow_mut();
            if l.as_ref().is_some_and(|t| t.epoch == token.stamp().epoch) {
                *l = None;
            }
        });
    }
}

impl Guest for Hello {
    type Session = Session;

    fn leader() -> Option<Tenure> {
        LEADER.with(|l| l.borrow().clone())
    }

    fn take_turn() -> Result<Tenure, String> {
        let turn = Hello::holding("turn", None).map_err(|e| format!("{e:?}"))?;
        match turn.try_acquire() {
            Ok(token) => Ok(tenure(&token)),
            Err(refusal) => Err(format!("refused: {refusal:?}")),
        }
    }

    fn end_turn() -> Result<(), String> {
        let turn = Hello::holding("turn", None).map_err(|e| format!("{e:?}"))?;
        match turn.held() {
            Some(token) => turn.release(&token).map_err(|e| format!("{e:?}")),
            None => Ok(()),
        }
    }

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
        noxerve::callables::new(async |_args| {
            Payload::encode(&Value::Text(format!("hello from worker {}", my_id())))
        })
    }

    fn seen(name: String) -> Option<WorkerId> {
        match Hello::state("visitors").and_then(|v| v.get(&name)) {
            Ok(Some(Value::Int(worker))) => Some(worker as WorkerId),
            _ => None,
        }
    }

    async fn relay(key: String) -> Result<String, String> {
        // A call's arguments are a list, one value per parameter.
        let none = Payload::encode(&Value::List(Vec::new()))?;
        let reply = functions::greet::GREETER.call_key(&key, none).await?;
        let Some(greeter) = reply.callables.first() else {
            return Err(format!("the worker for {key} returned no callable"));
        };
        let greeting = Hello::invoke(greeter, Payload::encode(&Value::Null)?).await?;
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
        Hello::state("visitors")?.put(&name, &Value::Int(my_id() as i64))?;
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
