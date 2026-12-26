//! A component of platform level 1, written against level 1's WIT with
//! wit-bindgen alone: its exports are plain functions, its calls go
//! through `peer`, and its `start` notes that it ran.

wit_bindgen::generate!({
    path: ["../../../../wit", "wit"],
    world: "test:one/guest",
    generate_all,
});

use exports::noxerve::platform::{callables, lifecycle};
use exports::test::one::probe;
use noxerve::platform::peer;
use noxerve::platform::types::{Error, Payload};
use test::one::witness;

/// How long `relay`'s call may take: ten seconds, in nanoseconds.
const RELAY_WITHIN: u64 = 10_000_000_000;

struct Guest;

impl lifecycle::Guest for Guest {
    fn start() -> Result<(), Error> {
        witness::note("start");
        Ok(())
    }

    fn stop() {}
}

impl callables::Guest for Guest {
    fn invoke(local_id: u64, _args: Payload) -> Result<Payload, Error> {
        Err(Error::NotFound(format!("no callable {local_id}")))
    }

    fn drop(_local_id: u64) {}
}

/// The text an error carries, as the host wrote it.
fn text(e: Error) -> String {
    match e {
        Error::NotFound(m)
        | Error::Unavailable(m)
        | Error::Denied(m)
        | Error::Invalid(m)
        | Error::Remote(m) => m,
        Error::Timeout => "timeout".into(),
    }
}

impl probe::Guest for Guest {
    fn echo(text: String) -> String {
        text
    }

    fn relay(key: Vec<u8>) -> Result<String, String> {
        use noxerve_datatype::Value;
        let args = Value::List(vec![Value::Text("hi".into())]);
        let args = noxerve_datatype::Payload::<()>::encode(&args, Vec::new())
            .map_err(|e| e.to_string())?;
        let args = Payload {
            data: args.data,
            callables: Vec::new(),
        };
        let reply =
            peer::call_key_within(&key, 0, "probe.echo", args, RELAY_WITHIN).map_err(text)?;
        let value = noxerve_datatype::Payload::<()> {
            data: reply.data,
            callables: Vec::new(),
        }
        .decode()
        .map_err(|e| e.to_string())?;
        match value {
            Value::Text(t) => Ok(t),
            other => Err(format!("not a text: {other:?}")),
        }
    }

    fn trap() {
        core::arch::wasm32::unreachable()
    }

    fn spin() -> u64 {
        witness::note("spinning");
        let mut turns = 0u64;
        while !witness::released() {
            turns += 1;
        }
        turns
    }
}

export!(Guest);
