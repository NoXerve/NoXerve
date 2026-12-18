//! Model checks of reconciliation with Stateright, over the real state
//! machine: every order of every message between whole copies that compare,
//! and between joining workers and their sources, with closed links,
//! crashes and writes; and eight planted bugs, each of which must be found
//! by the property that names its harm.
//!
//! `NOXERVE_MODEL_FAULTS` at 1 or more (the nightly run) adds a fault to the
//! run with one joining worker, a closed link to the one that compares
//! meanwhile, and a write to the one with two.

use std::time::Instant;

use noxerve_check::reconcile_model::{Action, ReconcileModel, ReconcileMutant, World, alive, dead};
use stateright::{Checker, HasDiscoveries, Model, Path};

const SAFETY: [&str; 6] = [
    "a covered name lacks nothing old",
    "nobody says too early what it may lack",
    "a write is newer than what the group held",
    "every joining worker ends whole",
    "no program waits for ever",
    "all copies end with the same",
];

const KEPT: &str = "a source keeps a question";
const MAY_LACK: &str = "a copy says what it may lack";
const WRITES: &str = "a program writes";

fn more_faults() -> u8 {
    let set = std::env::var("NOXERVE_MODEL_FAULTS").ok();
    set.map_or(0, |v| v.parse::<u8>().expect("a number").min(1))
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
}

fn trace(path: Path<World, Action>) -> String {
    let steps = path.into_vec().into_iter().map(|(state, action)| {
        let action = action.map_or(String::new(), |a| format!("{a:?}\n"));
        state.describe() + &action
    });
    steps.collect()
}

/// Explores `m` in full: no safety property fails, and these happen.
fn holds(name: &str, m: ReconcileModel, reached: &[&'static str]) {
    let start = Instant::now();
    let checker = m
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyFailures)
        .spawn_bfs()
        .join();
    for property in SAFETY {
        if let Some(path) = checker.discovery(property) {
            panic!("{name}: {property}: counterexample\n{}", trace(path));
        }
    }
    for property in reached {
        assert!(
            checker.discovery(property).is_some(),
            "{name}: never: {property}"
        );
    }
    let (states, took) = (checker.unique_state_count(), start.elapsed());
    println!(
        "{name}: {states} states, {} steps deep, {took:?}",
        checker.max_depth()
    );
}

/// The planted bug breaks `property`.
fn finds(mut m: ReconcileModel, mutant: ReconcileMutant, property: &'static str) {
    m.mutant = mutant;
    let checker = m
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([property].into()))
        .spawn_bfs()
        .join();
    let path = checker.discovery(property);
    let steps = path
        .unwrap_or_else(|| panic!("{mutant:?} was not found"))
        .into_vec()
        .len();
    println!(
        "{mutant:?}: found in {steps} steps, {} states",
        checker.unique_state_count()
    );
}

/// Three whole copies that differ: one lacks a name, one holds an older
/// version, and one holds dead what another holds alive.
fn comparing(differs: bool) -> ReconcileModel {
    ReconcileModel {
        whole: vec![
            (1, vec![(1, alive(1)), (2, alive(2)), (3, alive(1))]),
            (2, vec![(1, dead(1)), (2, alive(1)), (3, alive(1))]),
            (3, vec![(2, alive(2))]),
        ],
        joining: vec![],
        faults: 0,
        writes: 0,
        compare: Some(differs),
        mutant: ReconcileMutant::None,
    }
}

/// Two whole copies, one of which lags at a name, and one or two workers
/// that join; the second was admitted after the first, which is listed.
fn joining(two: bool, faults: u8, writes: u8) -> ReconcileModel {
    let mut joining = vec![(4, vec![1, 2])];
    if two {
        joining.push((5, vec![4, 1]));
    }
    ReconcileModel {
        whole: vec![
            (1, vec![(1, alive(2)), (2, alive(2)), (3, alive(1))]),
            (2, vec![(1, alive(2)), (2, alive(1)), (3, alive(1))]),
        ],
        joining,
        faults,
        writes,
        compare: None,
        mutant: ReconcileMutant::None,
    }
}

#[test]
fn copies_that_compare_end_with_the_join() {
    for differs in [false, true] {
        let mut m = comparing(differs);
        m.faults = 1;
        holds("comparing, a closed link", m, &[]);
    }
}

#[test]
fn a_joining_worker_ends_whole() {
    let m = joining(false, 3 + more_faults(), 2);
    holds("joining, three faults, two writes", m, &[WRITES, MAY_LACK]);
}

#[test]
fn joining_workers_never_wait_in_a_circle() {
    let m = joining(true, 2, more_faults());
    holds("two joining, two faults", m, &[KEPT, MAY_LACK]);
}

/// A worker that joins compares as the others do, and answers them, before
/// its copy is whole.
#[test]
fn joining_and_comparing_at_once_is_safe() {
    let mut m = joining(false, more_faults(), 1);
    m.compare = Some(false);
    holds("joining and comparing, one write", m, &[WRITES]);
}

#[test]
fn every_planted_bug_is_found() {
    use ReconcileMutant::*;
    finds(
        joining(false, 0, 0),
        BoundaryLeftOut,
        "a covered name lacks nothing old",
    );
    finds(
        joining(true, 0, 0),
        FalseCover,
        "a covered name lacks nothing old",
    );
    finds(
        joining(false, 1, 0),
        CoverOfTheGone,
        "a covered name lacks nothing old",
    );
    finds(
        joining(true, 2, 0),
        DoubtUnsaid,
        "a covered name lacks nothing old",
    );
    finds(
        joining(true, 2, 0),
        WaitForAny,
        "every joining worker ends whole",
    );
    finds(
        joining(false, 0, 1),
        WriteFirst,
        "a write is newer than what the group held",
    );
    finds(
        comparing(false),
        BlindDigest,
        "all copies end with the same",
    );
    finds(
        comparing(false),
        DeadLeftOut,
        "all copies end with the same",
    );
}
