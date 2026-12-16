//! Model checks of the epoch counter with Stateright, over the real
//! replicas, operations and recovery: three replicas and two clients.
//!
//! Every order of every request is explored in small runs: an increment
//! against a read, with a budget of faults (lost requests and replies,
//! duplicates, restarts, of which one may lose a replica's state), and a
//! compare-and-set against a read without faults. With
//! `NOXERVE_MODEL_FAULTS` at 1 or more (the nightly run), the first gets
//! that budget, and the compare-and-set runs against an increment instead
//! (about 5 million states each).
//!
//! Longer runs, with five operations and three faults, are explored by
//! random walks: `NOXERVE_MODEL_STATES` states for each (5 million by
//! default; the nightly run takes 300 million).

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::epoch_model::{Action, EpochModel, EpochMutant, Script, World};
use stateright::{Checker, HasDiscoveries, Model, Path, UniformChooser};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(0)
}

fn states() -> usize {
    std::env::var("NOXERVE_MODEL_STATES")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_STATES is a number"))
        .unwrap_or(5_000_000)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &EpochModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

const SAFETY: [&str; 4] = [
    "the history keeps the counter's laws",
    "no replica's epoch goes down",
    "a replica without its state answers nothing",
    "a recovered replica holds every completed epoch",
];

fn failures(m: &EpochModel, c: &impl Checker<EpochModel>) {
    let failed: Vec<_> = SAFETY
        .into_iter()
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// Checks `m` in full: no safety property fails, and the `sometimes`
/// properties named are reached.
fn check(what: &str, m: EpochModel, reached: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "epoch model, {what}, {} faults: {} states ({} unique), depth {}, {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    failures(&m, &c);
    for name in reached {
        assert!(c.discovery(name).is_some(), "never: {name}");
    }
}

/// Explores `m` by random walks from a fixed seed, up to `states()`
/// states: no safety property fails.
fn walk(what: &str, m: EpochModel, seed: u64) {
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(states())
        .target_max_depth(120)
        .spawn_simulation(seed, UniformChooser)
        .join();
    eprintln!(
        "epoch model, random walks, {what}: {} states, {:.1?}",
        c.state_count(),
        start.elapsed()
    );
    failures(&m, &c);
}

#[test]
fn increments_and_reads_keep_the_laws() {
    let faults = faults();
    let mut reached = vec!["every operation completes"];
    if faults > 0 {
        reached.push("a recovery completes");
    }
    check(
        "an increment and a read",
        EpochModel {
            max_number: 2,
            ..EpochModel::new([vec![Script::Increment], vec![Script::Read]], faults, 1)
        },
        &reached,
    );
}

#[test]
fn compare_and_set_keeps_the_laws() {
    let (other, reached) = if faults() == 0 {
        (
            Script::Read,
            vec!["every operation completes", "a compare-and-set swaps"],
        )
    } else {
        (
            Script::Increment,
            vec![
                "every operation completes",
                "a compare-and-set swaps",
                "a compare-and-set mismatches",
            ],
        )
    };
    check(
        "a compare-and-set",
        EpochModel {
            max_number: 2,
            ..EpochModel::new([vec![Script::AdvanceIf], vec![other]], 0, 0)
        },
        &reached,
    );
}

#[test]
fn random_runs_keep_the_laws() {
    let long = |scripts| EpochModel {
        max_number: 5,
        ..EpochModel::new(scripts, 3, 1)
    };
    walk(
        "increments and reads, 3 faults",
        long([
            vec![Script::Increment, Script::Read, Script::Increment],
            vec![Script::Increment, Script::Read],
        ]),
        1,
    );
    walk(
        "compare-and-sets and increments, 3 faults",
        long([
            vec![Script::AdvanceIf, Script::Increment, Script::AdvanceIf],
            vec![Script::Increment, Script::AdvanceIf, Script::Read],
        ]),
        2,
    );
}

/// An increment and a read, one fault that loses a replica's state, and a
/// planted bug.
fn small(mutant: EpochMutant) -> EpochModel {
    EpochModel {
        mutant,
        ..EpochModel::new([vec![Script::Increment], vec![Script::Read]], 1, 1)
    }
}

/// Finds a counterexample to the counter's laws in `m`.
fn finds_a_bug(m: EpochModel) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([SAFETY[0]].into()))
        .spawn_bfs()
        .join();
    let path = c
        .discovery(SAFETY[0])
        .expect("the model finds the planted bug");
    eprintln!("{:?}:\n{}", m.mutant, trace(&m, path));
}

/// Counting an answer whose state a recovery lost breaks the laws: the
/// recoveries named in replies are needed.
#[test]
fn an_answer_lost_in_a_recovery_must_not_count() {
    finds_a_bug(small(EpochMutant::NoVoid));
}

/// A replica that answers from nothing after losing its state breaks the
/// laws.
#[test]
fn a_replica_that_lost_its_state_must_recover_first() {
    finds_a_bug(small(EpochMutant::NoRecovery));
}
