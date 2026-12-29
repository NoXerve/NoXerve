//! The component of the law checks' tests, with counts in a declared map and a
//! declared register, notes in a file, a draw that differs on every call,
//! a read that lags, a call that never ends, and combiners. Which laws each
//! function keeps is the tests' business. Each test declares some in its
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
use std::sync::atomic::{AtomicI64, Ordering};

/// The declared map the counts are in.
const TALLIES: &str = "tallies";
/// The declared register the marks are in.
const MARKS: &str = "marks";

/// The writes made, which `stale` reports late.
static WRITES: AtomicI64 = AtomicI64::new(0);
/// The writes made when `stale` was last called.
static SEEN: AtomicI64 = AtomicI64::new(0);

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

fn store(state: &str) -> Store {
    Store::open(state).expect("the state is declared")
}

fn read(state: &str, name: &str) -> i64 {
    let Some(payload) = store(state).get(name.as_bytes()).expect("a read") else {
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

fn write(state: &str, name: &str, n: i64) {
    WRITES.fetch_add(1, Ordering::Relaxed);
    let encoded =
        noxerve_datatype::Payload::<()>::encode(&Value::Int(n), Vec::new()).expect("a count");
    let payload = Payload {
        data: encoded.data,
        callables: Vec::new(),
    };
    store(state)
        .put(name.as_bytes(), payload)
        .expect("a write");
}

/// A tab, which counts nothing.
struct Tab;

impl tally::GuestTab for Tab {
    fn new() -> Self {
        Tab
    }

    fn peek(&self) -> i64 {
        0
    }
}

impl tally::Guest for Guest {
    type Tab = Tab;

    fn count(name: String) -> i64 {
        read(TALLIES, &name)
    }

    fn set(name: String, value: i64) {
        write(TALLIES, &name, value);
    }

    fn bump(name: String) {
        write(TALLIES, &name, read(TALLIES, &name).wrapping_add(1));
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

    fn fmost(a: f64, b: f64) -> f64 {
        if a > b { a } else { b }
    }

    fn scale(a: f64, n: i64) -> f64 {
        a * n as f64
    }

    fn next(name: String) -> i64 {
        let n = read(TALLIES, &name).wrapping_add(1);
        write(TALLIES, &name, n);
        n
    }

    fn stale() -> i64 {
        SEEN.swap(WRITES.load(Ordering::Relaxed), Ordering::Relaxed)
    }

    fn spin() -> i64 {
        let mut turns: u64 = 0;
        loop {
            turns = std::hint::black_box(turns.wrapping_add(1));
        }
    }

    fn mark(name: String) {
        write(MARKS, &name, read(MARKS, &name).wrapping_add(1));
    }

    fn note(text: String) {
        use std::io::Write;
        let mut notes = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/data/notes")
            .expect("/data is declared");
        notes.write_all(text.as_bytes()).expect("a note");
    }
}

export!(Guest);
