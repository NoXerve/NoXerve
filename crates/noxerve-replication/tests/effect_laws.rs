//! Laws of effect records (R8), over every interleaving proptest finds.
//!
//! A slot is a linearizable cell: each change is one compare-and-set from
//! the value an attempt read, collected as the attempt's worker knows, and
//! a compare-and-set whose reply is lost may still take effect. Attempts of
//! calls with roots from a few callers read, step, claim, run and finish,
//! in any order; copies of calls whose roots are closed keep arriving,
//! some from earlier starts of their callers, at workers that have not
//! heard that those starts are over; callers' marks advance; callers
//! restart; runs stop; and collection runs between any two steps.
//!
//! The laws:
//!
//! - **Once while kept.** A key runs again only after every root that used
//!   its earlier run's record is [`RETAIN`] roots behind its caller's mark,
//!   or of a start that is over: no record is dropped while a caller may
//!   still send a copy that would need it, or repeat one of its last calls.
//! - **A root runs a key once.** No key runs twice for one root, whatever
//!   was collected and whatever the attempt's worker has heard.
//! - **Closed roots never run.** An attempt never runs for a root that is
//!   closed by what its worker knows.
//! - **Replays are the outcome.** Every replay answers with the outcome of
//!   the run whose record it read.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_replication::effect::{
    self, ArgsHash, Claim, KeyHash, Known, Root, Slot, State, Step, collect, finish, step,
};
use proptest::prelude::*;

const KEYS: u8 = 3;
const STARTS: u64 = 3;
/// Records outlive their roots by this many roots of their caller.
const RETAIN: u64 = 2;

#[derive(Clone, Debug)]
enum Action {
    /// A new attempt for key `k`, of root `n` of caller `s`'s current
    /// start, or with `late`, of its start before; with `deaf`, at a worker
    /// that has not heard which starts are over.
    Attempt {
        k: u8,
        s: u64,
        n: u64,
        late: bool,
        deaf: bool,
    },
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
    /// Caller `s` restarts: its start is over, and the next one begins.
    Over(u64),
    /// Collection.
    Collect,
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        2 => (0..KEYS, 0..STARTS, 0u64..6, prop::bool::weighted(0.2), any::<bool>())
            .prop_map(|(k, s, n, late, deaf)| Action::Attempt { k, s, n, late, deaf }),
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
    /// It read the slot, when the key's run, if any, was the given one,
    /// with the given outcome, if it had one.
    Read(Slot, Option<u64>, Option<Vec<u8>>),
    Running,
    Stopped,
}

#[derive(Clone, Debug)]
struct Attempt {
    k: u8,
    key: KeyHash,
    root: Root,
    claim: Claim,
    deaf: bool,
    phase: Phase,
}

/// What the attempt's worker knows: all of `known`, or, deaf, nothing of
/// which starts are over.
fn view(known: &Known, deaf: bool) -> Known {
    let mut v = known.clone();
    if deaf {
        v.over.clear();
    }
    v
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
    // Per key: the run of its current record, by the run of its claim.
    let mut run_of: BTreeMap<KeyHash, u64> = BTreeMap::new();
    let mut runs = 0u64;
    let mut incarnation = [1u64; STARTS as usize];
    // Every (key, root) that ran or used a record of the key.
    let mut used: BTreeSet<(KeyHash, Root)> = BTreeSet::new();
    let closed = |known: &Known, r: &Root| {
        known.marks.get(&r.start()).is_some_and(|&m| r.number < m)
            || known.over.contains(&r.start())
    };
    let began = |a: &Attempt,
                 known: &Known,
                 runs: &mut u64,
                 users: &mut BTreeMap<KeyHash, BTreeSet<Root>>,
                 used: &mut BTreeSet<(KeyHash, Root)>| {
        if closed(&view(known, a.deaf), &a.root) {
            return Err(format!("{:?} ran for a closed root", a.root));
        }
        if !used.insert((a.key, a.root)) {
            return Err(format!("{:?} ran its key a second time", a.root));
        }
        // A record is kept until every root that used it is RETAIN roots
        // behind its caller's mark, or of a start that is over.
        let gone = |r: &Root| {
            known
                .marks
                .get(&r.start())
                .is_some_and(|&m| r.number < m.saturating_sub(RETAIN))
                || known.over.contains(&r.start())
        };
        let earlier = users.entry(a.key).or_default();
        if let Some(kept) = earlier.iter().find(|r| !gone(r)) {
            return Err(format!(
                "the key ran again while root {kept:?} of its record was kept"
            ));
        }
        *earlier = BTreeSet::from([a.root]);
        *runs += 1;
        Ok(())
    };
    for act in actions {
        match *act {
            Action::Attempt {
                k,
                s,
                n,
                late,
                deaf,
            } => {
                let run = attempts.len() as u64;
                let current = incarnation[s as usize];
                attempts.push(Attempt {
                    k,
                    key: key(k),
                    root: Root {
                        worker: s,
                        incarnation: if late && current > 1 {
                            current - 1
                        } else {
                            current
                        },
                        number: n,
                    },
                    deaf,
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
                    a.phase = Phase::Read(
                        cell.clone(),
                        run_of.get(&a.key).copied(),
                        outcome.get(&a.key).cloned(),
                    );
                }
            }
            Action::Write { a: i, lost } if !attempts.is_empty() => {
                let i = i % attempts.len();
                let Phase::Read(seen, read_run, read_outcome) = attempts[i].phase.clone() else {
                    continue;
                };
                let a = attempts[i].clone();
                let args = args(a.k);
                // The runtime library collects what it read before each
                // step, as its worker knows.
                let v = view(&known, a.deaf);
                let base = collect(&seen, &v, RETAIN);
                let next = match step(&base, &a.key, &args, a.root, a.claim, &v) {
                    Step::Closed | Step::Conflict | Step::Wait(_) => {
                        attempts[i].phase = Phase::Reading;
                        continue;
                    }
                    Step::Replay(o) => {
                        // The outcome of the run whose record it read, which
                        // a newer run of the key may have replaced since.
                        if read_outcome.as_ref() != Some(&o) {
                            return Err(format!("replayed {o:?}, not the outcome of the run"));
                        }
                        if read_run == run_of.get(&a.key).copied() {
                            users.entry(a.key).or_default().insert(a.root);
                        }
                        used.insert((a.key, a.root));
                        attempts[i].phase = Phase::Stopped;
                        continue;
                    }
                    Step::Mine => {
                        // Its claim took effect, and was counted then.
                        attempts[i].phase = Phase::Running;
                        continue;
                    }
                    Step::Uncertain(c) => {
                        let Some(next) = finish(&base, &a.key, c, b"uncertain".to_vec()) else {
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
                    run_of.insert(a.key, a.claim.run);
                }
                // A claim that takes effect is the key's run: the function
                // runs under it, now or once the attempt learns of it.
                if next.1 {
                    began(&a, &known, &mut runs, &mut users, &mut used)?;
                } else {
                    users.entry(a.key).or_default().insert(a.root);
                    used.insert((a.key, a.root));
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
                let start = (s, incarnation[s as usize]);
                *known.marks.entry(start).or_default() += by;
            }
            Action::Over(s) => {
                let i = &mut incarnation[s as usize];
                known.over.insert((s, *i));
                *i += 1;
            }
            Action::Collect => cell = collect(&cell, &known, RETAIN),
            _ => {}
        }
        // The cell always encodes and decodes to itself.
        if Slot::decode(&cell.encode()).as_ref() != Ok(&cell) {
            return Err("the slot does not round-trip".into());
        }
    }
    Ok(())
}

/// Found under coverage: a worker that has not heard that its caller's
/// start is over reads the record of key 1, done by run 0; the start ends,
/// collection drops the record, and a root of the next start runs the key
/// again. The first attempt then replays what it read: run 0's outcome,
/// the right answer for its root, though the key's newest run is another.
#[test]
fn a_replay_answers_with_the_run_it_read() {
    let attempt = |k, n, deaf| Action::Attempt {
        k,
        s: 0,
        n,
        late: false,
        deaf,
    };
    let write = |a| Action::Write { a, lost: false };
    let mut actions = vec![
        attempt(1, 1, false),
        Action::Read(0),
        write(0),
        Action::Finish(0),
        attempt(1, 0, true),
        Action::Read(13745),
        write(10237),
    ];
    actions.extend(std::iter::repeat_n(attempt(0, 0, false), 5));
    actions.push(Action::Read(21967));
    actions.extend(std::iter::repeat_n(attempt(0, 0, false), 3));
    actions.push(Action::Over(0));
    actions.extend([
        attempt(0, 0, false),
        attempt(1, 0, false),
        attempt(0, 0, false),
    ]);
    actions.extend([Action::Read(2013), write(50516)]);
    actions.extend(std::iter::repeat_n(attempt(0, 0, false), 8));
    actions.push(write(15310));
    assert_eq!(run(&actions), Ok(()));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// R8: once while kept, closed roots never run, replays are the
    /// outcome, and the slot's encoding round-trips.
    #[test]
    fn effect_records_take_each_key_once(actions in prop::collection::vec(action(), 1..120)) {
        prop_assert_eq!(run(&actions), Ok(()));
    }

    /// R8: collection is idempotent, and drops exactly the records all of
    /// whose roots are `RETAIN` behind their callers' marks, unless they
    /// run under a claim that has not stopped.
    #[test]
    fn collection_keeps_open_records(
        actions in prop::collection::vec(action(), 1..80),
        marks in prop::collection::vec((0..STARTS, 0u64..8), 0..4),
    ) {
        let _ = run(&actions);
        let mut cell = Slot::default();
        let mut known = Known::default();
        for (i, a) in actions.iter().enumerate() {
            if let Action::Attempt { k, s, n, .. } = *a {
                let root = Root { worker: s, incarnation: 1, number: n };
                let claim = Claim { worker: 9, incarnation: 1, run: i as u64 };
                match step(&cell, &key(k), &args(k), root, claim, &known) {
                    // Every other claim finishes; the rest still run.
                    Step::Claim(next) if i % 2 == 0 => {
                        cell = finish(&next, &key(k), claim, vec![]).expect("its claim");
                    }
                    Step::Claim(next) | Step::Adopt(next) => cell = next,
                    _ => {}
                }
            }
        }
        for (s, m) in marks {
            known.marks.insert((s, 1), m);
        }
        let once = collect(&cell, &known, RETAIN);
        prop_assert_eq!(collect(&once, &known, RETAIN), once.clone());
        for (k, rec) in &cell.records {
            let kept = matches!(rec.state, State::Running(_))
                || rec.users.iter().any(|r| {
                    known
                        .marks
                        .get(&r.start())
                        .is_none_or(|&m| r.number >= m.saturating_sub(RETAIN))
                });
            prop_assert_eq!(once.records.contains_key(k), kept);
        }
    }
}
