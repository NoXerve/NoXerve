//! The component of the law checks' tests: counts in a declared map, a
//! draw that differs on every call, and combiners. Which laws each
//! function keeps is the tests' business: each test declares some in its
//! manifest, and the packer checks them.

wit_bindgen::generate!({
    path: ["../../../../wit", "wit"],
    world: "test:laws/guest",
    generate_all,
});

use exports::noxerve::platform::{callables, lifecycle};
use exports::test::laws::tally;
use noxerve::platform::state::Store;
use noxerve::platform::types::{Error, Payload};
use noxerve_datatype::Value;

/// The declared map the counts are in.
const TALLIES: &str = "tallies";

struct Guest;

impl lifecycle::Guest for Guest {
    fn start() -> Result<(), Error> {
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

fn store() -> Store {
    Store::open(TALLIES).expect("tallies is declared")
}

fn read(name: &str) -> i64 {
    let Some(payload) = store().get(name.as_bytes()).expect("a read") else {
        return 0;
    };
    let value = noxerve_datatype::Payload::<()> {
        data: payload.data,
        callables: Vec::new(),
    }
    .decode()
    .expect("a count");
    match value {
        Value::Int(n) => n,
        _ => 0,
    }
}

fn write(name: &str, n: i64) {
    let encoded =
        noxerve_datatype::Payload::<()>::encode(&Value::Int(n), Vec::new()).expect("a count");
    let payload = Payload {
        data: encoded.data,
        callables: Vec::new(),
    };
    store().put(name.as_bytes(), payload).expect("a write");
}

impl tally::Guest for Guest {
    fn count(name: String) -> i64 {
        read(&name)
    }

    fn set(name: String, value: i64) {
        write(&name, value);
    }

    fn bump(name: String) {
        write(&name, read(&name).wrapping_add(1));
    }

    fn roll() -> u32 {
        use std::hash::BuildHasher;
        // Each RandomState takes new keys, so each call hashes anew.
        (std::collections::hash_map::RandomState::new().hash_one(0u8) >> 32) as u32
    }

    fn most(a: i64, b: i64) -> i64 {
        a.max(b)
    }

    fn join(a: String, b: String) -> String {
        a + &b
    }

    fn less(a: i64, b: i64) -> i64 {
        a.wrapping_sub(b)
    }

    fn plus(a: i64, b: i64) -> i64 {
        a.wrapping_add(b)
    }

    fn fsum(a: f64, b: f64) -> f64 {
        a + b
    }
}

export!(Guest);
