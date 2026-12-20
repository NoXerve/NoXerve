//! Model checks of reconciliation with Stateright, over the real state
//! machine: every order of every message between whole copies that compare,
//! and between joining workers and their sources, with closed links,
//! crashes and writes, also when workers that join hold items from deltas
//! before they cover anything; and eleven planted bugs, each of which must
//! be found by the property that names its harm.
//!
//! `NOXERVE_MODEL_FAULTS` at 1 or more (the nightly run) adds a fault to the
//! run with one joining worker, a closed link to the one that compares
//! meanwhile, and a write to the one with two.

use std::time::Instant;

use noxerve_check::reconcile_model::{
    Action, Partly, ReconcileModel, ReconcileMutant, World, alive, dead,
};
use noxerve_replication::reconcile::Range;
use stateright::{Checker, HasDiscoveries, Model, Path};

const SAFETY: [&str; 7] = [
    "a covered name lacks nothing old",
    "nobody says too early what it may lack",
    "a write is newer than what the group held",
    "every joining worker ends whole",
    "no program waits for ever",
    "all copies end with the same",
    "no doubt outlasts a copy without it",
];

const KEPT: &str = "a source keeps a question";
const MAY_LACK: &str = "a copy says what it may lack";
const DOUBT_ENDS: &str = "a doubt ends";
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

/// The shortest way to break `property`, if there is one.
fn shortest(m: ReconcileModel, property: &'static str) -> (Option<Path<World, Action>>, usize) {
    let checker = m
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([property].into()))
        .spawn_bfs()
        .join();
    (checker.discovery(property), checker.unique_state_count())
}

/// Explores `m` in full: no safety property fails, and these happen. Depth
/// first, which keeps far fewer states in memory.
fn holds(name: &str, m: ReconcileModel, reached: &[&'static str]) {
    let start = Instant::now();
    let checker = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyFailures)
        .spawn_dfs()
        .join();
    for property in SAFETY {
        if checker.discovery(property).is_some() {
            let path = shortest(m, property).0.expect("it was found");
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
    let (path, states) = shortest(m, property);
    let path = path.unwrap_or_else(|| panic!("{mutant:?} was not found"));
    let steps = path.into_vec().len();
    println!("{mutant:?}: found in {steps} steps, {states} states");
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
        early: vec![],
        partly: vec![],
        faults: 0,
        returns: false,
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
        early: vec![],
        partly: vec![],
        faults,
        returns: false,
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

/// One whole copy that is cut off and returns, and one or two workers that
/// join, the second with the first as a source.
fn returning(two: bool) -> ReconcileModel {
    let mut m = joining(two, 1, 0);
    m.whole.truncate(1);
    m.joining[0].1 = vec![1];
    m.returns = true;
    m.compare = Some(false);
    m
}

#[test]
fn a_member_that_returns_ends_every_doubt() {
    holds("a member returns", returning(true), &[MAY_LACK, DOUBT_ENDS]);
}

/// Three workers whose sources were gone before they had taken everything:
/// each is sure of other names, the first of names between two doubts, and
/// nobody is sure of the first name.
fn partly_in_doubt() -> ReconcileModel {
    let partly = |id, (from, to), items| Partly {
        id,
        sure: vec![Range::new(from, to)],
        items,
    };
    let (two, three) = ((2, alive(1)), (3, alive(1)));
    let mut m = comparing(false);
    m.whole.clear();
    m.partly = vec![
        partly(4, (Some(2), Some(3)), vec![two.clone()]),
        partly(5, (Some(2), None), vec![two, three.clone()]),
        partly(6, (Some(3), Some(4)), vec![three]),
    ];
    m
}

#[test]
fn a_doubt_ends_name_by_name() {
    let mut m = partly_in_doubt();
    m.faults = 1 + more_faults();
    holds("partly in doubt, a closed link", m, &[]);
}

/// A worker that joins holds older items from deltas, and a name that only
/// a delta brought: it claims its digest, and its sources answer by rank.
/// The first one listed is whole but in doubt of every name, and the second
/// is sure, and holds a name that the first lacks.
fn with_deltas(faults: u8) -> ReconcileModel {
    let mut m = joining(false, faults, 0);
    m.whole = vec![(1, vec![(1, alive(2)), (2, alive(1))])];
    m.partly = vec![Partly {
        id: 2,
        sure: vec![],
        items: vec![(1, alive(2))],
    }];
    m.joining = vec![(4, vec![2, 1])];
    m.early = vec![(0, alive(1)), (1, alive(1))];
    m
}

#[test]
fn a_joining_worker_with_deltas_lacks_nothing_it_covers() {
    let m = with_deltas(1 + more_faults());
    holds("joining with deltas, a closed link", m, &[MAY_LACK]);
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
        partly_in_doubt(),
        FirstDoubtOnly,
        "no doubt outlasts a copy without it",
    );
    finds(
        returning(false),
        ReturnDoubted,
        "no doubt outlasts a copy without it",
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
    // One early item, so that it claims its ranks, and the name left out
    // is one it lacks: a check can't see what neither side counts.
    let mut m = joining(false, 0, 0);
    m.early = vec![(1, alive(2))];
    finds(m, LacksUnchecked, "a covered name lacks nothing old");
}

/// A question that follows an answer by rank and names none of the names
/// under which the asker holds less: once a planted bug that the model
/// found, now repaired, as the answer's check differs from what the asker
/// holds of the names it meant, and it asks again with its items.
#[test]
fn a_question_that_names_nothing_is_repaired_by_the_check() {
    let mut m = joining(false, 0, 0);
    m.early = vec![(0, alive(1)), (1, alive(1))];
    m.mutant = ReconcileMutant::NamesLeftOut;
    holds("names left out", m, &[]);
}
