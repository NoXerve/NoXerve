//! Laws of effect records (R8), over every interleaving proptest finds.
//!
//! A slot is a linearizable cell: each change is one compare-and-set from
//! the value an attempt read, and a compare-and-set whose reply is lost may
//! still take effect. Attempts of calls with roots from a few caller starts
//! read, step, claim, run and finish, in any order; copies of calls whose
//! roots are closed keep arriving; callers' marks advance; starts end; and
//! collection runs between any two steps.
//!
//! The laws:
//!
//! - **Once per open root.** A key runs again only after every root that
//!   used its earlier run's record is closed: no record is dropped while a
//!   caller may still send a copy that would need it.
//! - **Closed roots never run.** An attempt never runs for a root that is
//!   closed, by its caller's mark or because its start is over.
//! - **Replays are the outcome.** Every replay answers with the outcome of
//!   the run whose record it read.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_replication::effect::{
    self, ArgsHash, Claim, KeyHash, Known, Root, Slot, Step, collect, finish, step,
};
use proptest::prelude::*;

const KEYS: u8 = 3;
const STARTS: u64 = 3;

#[derive(Clone, Debug)]
enum Action {
    /// A new attempt for key `k`, of root `n` of start `s`.
    Attempt { k: u8, s: u64, n: u64 },
    /// Attempt `a` reads the slot.
    Read(usize),
    /// Attempt `a` writes what its step says, from what it read; with
    /// `lost`, the write takes effect but the attempt is told it failed.
    Write { a: usize, lost: bool },
    /// Attempt `a`, running, finishes.
    Finish(usize),
    /// Attempt `a`'s worker crashes: it stops for good.
    Crash(usize),
    /// Start `s`'s mark rises by `by`.
    Mark { s: u64, by: u64 },
    /// Start `s` is over.
    Over(u64),
    /// Collection.
    Collect,
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        2 => (0..KEYS, 0..STARTS, 0u64..6).prop_map(|(k, s, n)| Action::Attempt { k, s, n }),
        4 => any::<prop::sample::Index>().prop_map(|i| Action::Read(i.index(1 << 16))),
        4 => (any::<prop::sample::Index>(), prop::bool::weighted(0.2))
            .prop_map(|(i, lost)| Action::Write { a: i.index(1 << 16), lost }),
        2 => any::<prop::sample::Index>().prop_map(|i| Action::Finish(i.index(1 << 16))),
        1 => any::<prop::sample::Index>().prop_map(|i| Action::Crash(i.index(1 << 16))),
        1 => (0..STARTS, 0u64..3).prop_map(|(s, by)| Action::Mark { s, by }),
        1 => (0..STARTS).prop_map(Action::Over),
        1 => Just(Action::Collect),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    Read(Slot),
    Running,
    Stopped,
}

#[derive(Clone, Debug)]
struct Attempt {
    k: u8,
    key: KeyHash,
    root: Root,
    claim: Claim,
    phase: Phase,
}

fn key(k: u8) -> KeyHash {
    effect::key_hash("f", &[k])
}

fn args(k: u8) -> ArgsHash {
    effect::args_hash(&[k])
}

/// Runs `actions`; an error names the law broken.
fn run(actions: &[Action]) -> Result<(), String> {
    let mut cell = Slot::default();
    let mut known = Known::default();
    let mut attempts: Vec<Attempt> = Vec::new();
    // Per key: the roots that used the current run's record, and its outcome.
    let mut users: BTreeMap<KeyHash, BTreeSet<Root>> = BTreeMap::new();
    let mut outcome: BTreeMap<KeyHash, Vec<u8>> = BTreeMap::new();
    let mut runs = 0u64;
    let closed = |known: &Known, r: &Root| {
        known.marks.get(&r.start()).is_some_and(|&m| r.number < m)
            || known.over.contains(&r.start())
    };
    let began = |a: &Attempt,
                 known: &Known,
                 runs: &mut u64,
                 users: &mut BTreeMap<KeyHash, BTreeSet<Root>>| {
        if closed(known, &a.root) {
            return Err(format!("{:?} ran for a closed root", a.root));
        }
        let earlier = users.entry(a.key).or_default();
        if let Some(open) = earlier.iter().find(|r| !closed(known, r)) {
            return Err(format!(
                "the key ran again while root {open:?} of its record was open"
            ));
        }
        *earlier = BTreeSet::from([a.root]);
        *runs += 1;
        Ok(())
    };
    for act in actions {
        match *act {
            Action::Attempt { k, s, n } => {
                let run = attempts.len() as u64;
                attempts.push(Attempt {
                    k,
                    key: key(k),
                    root: Root {
                        worker: s,
                        incarnation: 1,
                        number: n,
                    },
                    claim: Claim {
                        worker: 100 + run % 4,
                        incarnation: 1,
                        run,
                    },
                    phase: Phase::Reading,
                });
            }
            Action::Read(i) if !attempts.is_empty() => {
                let n = attempts.len();
                let a = &mut attempts[i % n];
                if a.phase == Phase::Reading {
                    a.phase = Phase::Read(cell.clone());
                }
            }
            Action::Write { a: i, lost } if !attempts.is_empty() => {
                let i = i % attempts.len();
                let Phase::Read(seen) = attempts[i].phase.clone() else {
                    continue;
                };
                let a = attempts[i].clone();
                let args = args(a.k);
                let next = match step(&seen, &a.key, &args, a.root, a.claim, &known) {
                    Step::Closed | Step::Conflict | Step::Wait(_) => {
                        attempts[i].phase = Phase::Reading;
                        continue;
                    }
                    Step::Replay(o) => {
                        if outcome.get(&a.key) != Some(&o) {
                            return Err(format!("replayed {o:?}, not the outcome of the run"));
                        }
                        users.entry(a.key).or_default().insert(a.root);
                        attempts[i].phase = Phase::Stopped;
                        continue;
                    }
                    Step::Mine => {
                        // Its claim took effect, and was counted then.
                        attempts[i].phase = Phase::Running;
                        continue;
                    }
                    Step::Uncertain(c) => {
                        let Some(next) = finish(&seen, &a.key, c, b"uncertain".to_vec()) else {
                            attempts[i].phase = Phase::Reading;
                            continue;
                        };
                        if cell == seen {
                            cell = next;
                            outcome.insert(a.key, b"uncertain".to_vec());
                        }
                        attempts[i].phase = Phase::Reading;
                        continue;
                    }
                    Step::Claim(next) => (next, true),
                    Step::Adopt(next) => (next, false),
                };
                if cell != seen {
                    attempts[i].phase = Phase::Reading;
                    continue;
                }
                cell = next.0;
                if next.1 {
                    outcome.remove(&a.key);
                }
                // A claim that takes effect is the key's run: the function
                // runs under it, now or once the attempt learns of it.
                if next.1 {
                    began(&a, &known, &mut runs, &mut users)?;
                } else {
                    users.entry(a.key).or_default().insert(a.root);
                }
                attempts[i].phase = if next.1 && !lost {
                    Phase::Running
                } else {
                    // Taken, but a lost reply: the attempt reads again.
                    Phase::Reading
                };
            }
            Action::Finish(i) if !attempts.is_empty() => {
                let i = i % attempts.len();
                if attempts[i].phase != Phase::Running {
                    continue;
                }
                let a = attempts[i].clone();
                let o = format!("ran by {}", a.claim.run).into_bytes();
                if let Some(next) = finish(&cell, &a.key, a.claim, o.clone()) {
                    cell = next;
                    outcome.insert(a.key, o);
                }
                attempts[i].phase = Phase::Stopped;
            }
            Action::Crash(i) if !attempts.is_empty() => {
                let i = i % attempts.len();
                let a = &mut attempts[i];
                if a.phase == Phase::Running {
                    known.stopped.insert(a.claim);
                }
                a.phase = Phase::Stopped;
            }
            Action::Mark { s, by } => {
                *known.marks.entry((s, 1)).or_default() += by;
            }
            Action::Over(s) => {
                known.over.insert((s, 1));
            }
            Action::Collect => cell = collect(&cell, &known),
            _ => {}
        }
        // The cell always encodes and decodes to itself.
        if Slot::decode(&cell.encode()).as_ref() != Ok(&cell) {
            return Err("the slot does not round-trip".into());
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// R8: once per open root, closed roots never run, replays are the
    /// outcome, and the slot's encoding round-trips.
    #[test]
    fn effect_records_take_each_key_once(actions in prop::collection::vec(action(), 1..120)) {
        prop_assert_eq!(run(&actions), Ok(()));
    }

    /// R8: collection is idempotent and never drops a record that a root
    /// still open uses.
    #[test]
    fn collection_keeps_open_records(
        actions in prop::collection::vec(action(), 1..80),
        marks in prop::collection::vec((0..STARTS, 0u64..8), 0..4),
    ) {
        let _ = run(&actions);
        let mut cell = Slot::default();
        let mut known = Known::default();
        for (i, a) in actions.iter().enumerate() {
            if let Action::Attempt { k, s, n } = *a {
                let root = Root { worker: s, incarnation: 1, number: n };
                let claim = Claim { worker: 9, incarnation: 1, run: i as u64 };
                match step(&cell, &key(k), &args(k), root, claim, &known) {
                    Step::Claim(next) | Step::Adopt(next) => cell = next,
                    _ => {}
                }
            }
        }
        for (s, m) in marks {
            known.marks.insert((s, 1), m);
        }
        let once = collect(&cell, &known);
        prop_assert_eq!(collect(&once, &known), once.clone());
        for (k, rec) in &cell.records {
            let open = rec.users.iter().any(|r| known.marks.get(&r.start()).is_none_or(|&m| r.number >= m));
            prop_assert_eq!(once.records.contains_key(k), open);
        }
    }
}
