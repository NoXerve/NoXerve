//! Histories of operations on registers, and a linearizability checker for
//! them, with reads, writes and compare-and-sets.
//!
//! Each event takes a number from one counter shared by every task of the
//! test, so the numbers order invocations and returns as they happened in
//! this process: the real-time order the checker needs, read from a counter
//! rather than a clock.
//!
//! The checker is the search of Wing and Gong with Lowe's memoization: it
//! looks for an order of the operations that respects that real-time order
//! and the register's sequential behaviour. An operation that failed
//! without an answer may or may not have taken effect, and is either
//! placed anywhere after its invocation or left out.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

/// What an operation did, as the client saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    /// Read this value; `None`: nothing written.
    Read(Option<i64>),
    /// Wrote this value.
    Write(i64),
    /// A compare-and-set from `expect` to `new`; `swapped` is whether it
    /// did, if known.
    Cas {
        /// The value it expected.
        expect: Option<i64>,
        /// The value it stores if the expected one is there.
        new: i64,
        /// Whether it swapped, when an answer came.
        swapped: Option<bool>,
    },
}

/// One operation on one key.
#[derive(Clone, Debug)]
pub struct Event {
    /// The key.
    pub key: String,
    /// What it did.
    pub op: Op,
    /// When it was invoked.
    pub call: u64,
    /// When it returned; `None` if no answer came, so it may or may not
    /// have taken effect.
    pub ret: Option<u64>,
}

/// A history being recorded by many tasks at once.
#[derive(Default)]
pub struct History {
    clock: AtomicU64,
    events: Mutex<Vec<Event>>,
    /// Wakes whoever waits on an operation recorded.
    pub news: Arc<Notify>,
}

impl History {
    /// An empty history.
    pub fn new() -> History {
        History::default()
    }

    /// The next number of the history's clock: call it just before an
    /// operation is invoked.
    pub fn now(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Records an operation invoked at `call`. Pass `answered` as true when
    /// an answer came; the return is read from the clock now.
    pub fn record(&self, key: &str, op: Op, call: u64, answered: bool) {
        let ret = answered.then(|| self.now());
        self.events.lock().expect("history lock").push(Event {
            key: key.to_string(),
            op,
            call,
            ret,
        });
        self.news.notify_waiters();
    }

    /// The events recorded so far.
    pub fn events(&self) -> Vec<Event> {
        self.events.lock().expect("history lock").clone()
    }

    /// Checks every key's history; the first key that is not linearizable,
    /// with its events, on failure.
    pub fn check(&self) -> Result<(), String> {
        let mut by_key: BTreeMap<String, Vec<Event>> = BTreeMap::new();
        for e in self.events() {
            by_key.entry(e.key.clone()).or_default().push(e);
        }
        for (key, events) in by_key {
            if !linearizable(&events) {
                return Err(format!("{key} is not linearizable: {events:#?}"));
            }
        }
        Ok(())
    }
}

/// What `op` does to a register holding `value`: the new value, or `None`
/// if the op could not have seen `value`.
fn step(op: Op, value: Option<i64>, answered: bool) -> Option<Option<i64>> {
    match op {
        Op::Read(v) if !answered || v == value => Some(value),
        Op::Read(_) => None,
        Op::Write(v) => Some(Some(v)),
        Op::Cas {
            expect,
            new,
            swapped,
        } => {
            let matches = expect == value;
            match swapped {
                Some(s) if s != matches => None,
                _ if matches => Some(Some(new)),
                _ => Some(value),
            }
        }
    }
}

/// Whether one key's history is linearizable for a register that starts
/// with nothing.
pub fn linearizable(events: &[Event]) -> bool {
    // Reads without an answer tell nothing.
    let ops: Vec<&Event> = events
        .iter()
        .filter(|e| e.ret.is_some() || !matches!(e.op, Op::Read(_)))
        .collect();
    assert!(ops.len() <= 128, "history too long for the checker");
    let mut seen: HashSet<(u128, Option<i64>)> = HashSet::new();
    search(&ops, 0, None, &mut seen)
}

fn search(
    ops: &[&Event],
    done: u128,
    value: Option<i64>,
    seen: &mut HashSet<(u128, Option<i64>)>,
) -> bool {
    let pending = |i: usize| done & (1u128 << i) == 0;
    // Every answered operation placed: the rest never took effect.
    let Some(horizon) = (0..ops.len())
        .filter(|&i| pending(i))
        .filter_map(|i| ops[i].ret)
        .min()
    else {
        return true;
    };
    for i in (0..ops.len()).filter(|&i| pending(i)) {
        // Only an operation invoked before every pending one returned can
        // come next.
        if ops[i].call > horizon {
            continue;
        }
        if let Some(next) = step(ops[i].op, value, ops[i].ret.is_some()) {
            let done = done | (1u128 << i);
            if seen.insert((done, next)) && search(ops, done, next, seen) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(op: Op, call: u64, ret: Option<u64>) -> Event {
        Event {
            key: "k".into(),
            op,
            call,
            ret,
        }
    }

    #[test]
    fn a_stale_read_after_a_write_is_caught() {
        let h = [ev(Op::Write(1), 1, Some(2)), ev(Op::Read(None), 3, Some(4))];
        assert!(!linearizable(&h));
        let h = [ev(Op::Write(1), 1, Some(4)), ev(Op::Read(None), 2, Some(3))];
        assert!(linearizable(&h));
    }

    #[test]
    fn two_swaps_from_one_value_are_caught() {
        let cas = |new, call, ret| {
            ev(
                Op::Cas {
                    expect: None,
                    new,
                    swapped: Some(true),
                },
                call,
                ret,
            )
        };
        assert!(!linearizable(&[cas(1, 1, Some(3)), cas(2, 2, Some(4))]));
        // One of them without an answer may have failed.
        let unknown = ev(
            Op::Cas {
                expect: None,
                new: 2,
                swapped: None,
            },
            2,
            None,
        );
        assert!(linearizable(&[cas(1, 1, Some(3)), unknown]));
    }

    #[test]
    fn a_write_without_an_answer_may_or_may_not_count() {
        let h = [
            ev(Op::Write(1), 1, None),
            ev(Op::Read(Some(1)), 2, Some(3)),
            ev(Op::Read(Some(1)), 4, Some(5)),
        ];
        assert!(linearizable(&h));
        let h = [ev(Op::Write(1), 1, None), ev(Op::Read(None), 2, Some(3))];
        assert!(linearizable(&h));
        let h = [
            ev(Op::Write(1), 1, None),
            ev(Op::Read(Some(1)), 2, Some(3)),
            ev(Op::Read(None), 4, Some(5)),
        ];
        assert!(!linearizable(&h));
    }
}
