//! Model checks of the epoch counter with Stateright, over the real
//! replicas, operations and recovery.
//!
//! Each check runs three replicas and two clients. Every order of every
//! request is explored, so the scripts are small: an increment and a read
//! against an increment, with a budget of one fault, and an increment
//! against a compare-and-set, with one fault fewer. A fault is a lost
//! request or reply, a duplicate, or a restart; one fault may also lose a
//! replica's state. `NOXERVE_MODEL_FAULTS` changes the budget: every change
//! runs 1 (about 1 million states), a nightly run 2.

use std::time::Instant;

use noxerve_check::epoch_model::{Action, EpochModel, EpochMutant, Script, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(1)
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

/// Checks `m` in full: no safety property fails, and the `sometimes`
/// properties named are reached.
fn check(what: &str, m: EpochModel, reached: &[&'static str]) {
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
    let failed: Vec<_> = SAFETY
        .into_iter()
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    for name in reached {
        assert!(c.discovery(name).is_some(), "never: {name}");
    }
}

#[test]
fn increments_and_reads_keep_the_laws() {
    check(
        "increments and reads",
        EpochModel::new(
            [
                vec![Script::Increment, Script::Read],
                vec![Script::Increment],
            ],
            faults(),
            1,
        ),
        &["every operation completes", "a recovery completes"],
    );
}

#[test]
fn compare_and_set_keeps_the_laws() {
    let faults = faults().saturating_sub(1);
    let mut reached = vec![
        "every operation completes",
        "a compare-and-set swaps",
        "a compare-and-set mismatches",
    ];
    if faults > 0 {
        reached.push("a recovery completes");
    }
    check(
        "compare-and-set",
        EpochModel::new(
            [vec![Script::Increment], vec![Script::AdvanceIf]],
            faults,
            1,
        ),
        &reached,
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
