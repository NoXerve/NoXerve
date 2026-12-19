//! Model checks of how a name's first set is decided, with Stateright, over
//! the real deciders, decisions, moves and recoveries.
//!
//! Every order of every request is explored in small runs: two users with
//! different sets; a user against a part that grows, replaces a member, or
//! is left by one; a loss of state at any point of these. Longer runs, with
//! several changes of the deciders, losses one after another, kills and
//! lost messages, are random walks: `NOXERVE_MODEL_STATES` states each (the
//! nightly run takes more), and 300,000 by default. From where a walk ends,
//! and from some of its states, everything has to end without further
//! faults.
//!
//! Each planted bug ([`PartsMutant`]) is found.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::parts_model::{
    Action, Change, LateRequests, PartsModel, PartsMutant, Task, World,
};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The most states of an exhaustive check: more don't fit the memory of a
/// CI runner, and a check that was cut off says nothing.
const MOST_STATES: usize = 600_000_000;

const LINEAR: &str = "the name's history is linearizable";
const PROGRESS: &str = "everything under way can end";

const SAFETY: [&str; 5] = [
    LINEAR,
    "a name has one first set",
    "a number has one set of deciders",
    "a decider without its state answers nothing",
    PROGRESS,
];

fn env(name: &str) -> Option<usize> {
    let value = std::env::var(name).ok()?;
    Some(value.parse().expect("a number"))
}

/// Whether the nightly run asks for the larger searches.
fn nightly() -> bool {
    env("NOXERVE_MODEL_FAULTS").is_some_and(|f| f > 1)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &PartsModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

fn failures(m: &PartsModel, c: &impl Checker<PartsModel>) {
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

/// Checks `m` in full: no law fails, and the `sometimes` properties named
/// are reached.
fn check(what: &str, m: &PartsModel, reached: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads());
    let c = c.target_state_count(MOST_STATES).spawn_dfs().join();
    eprintln!(
        "parts model, {what}: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    failures(m, &c);
    for name in reached {
        assert!(c.discovery(name).is_some(), "{what}, never: {name}");
    }
    assert!(
        c.state_count() < MOST_STATES,
        "{what}: more states than that"
    );
}

/// Explores `m` by random walks from a fixed seed: no law fails.
fn walk(what: &str, m: &PartsModel, seed: u64, reached: &[&'static str]) {
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(env("NOXERVE_MODEL_STATES").unwrap_or(300_000))
        .target_max_depth(200)
        .spawn_simulation(seed, LateRequests)
        .join();
    eprintln!(
        "parts model, random walks, {what}: {} states, {:.1?}",
        c.state_count(),
        start.elapsed()
    );
    failures(m, &c);
    for name in reached {
        assert!(c.discovery(name).is_some(), "{what}, never: {name}");
    }
}

/// Walks `m` with `mutant` planted until it finds that `name` fails.
fn finds(m: PartsModel, mutant: PartsMutant, name: &'static str) {
    let m = PartsModel { mutant, ..m };
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .target_state_count(20_000_000)
        .target_max_depth(200)
        .spawn_simulation(1, LateRequests)
        .join();
    let (states, took) = (c.state_count(), start.elapsed());
    eprintln!("{mutant:?}: {states} states, {took:.1?}");
    let path = c.discovery(name);
    let path = path.unwrap_or_else(|| panic!("{mutant:?} is not found: {name}"));
    eprintln!("{}", trace(&m, path));
}

fn uses(set: &[u64]) -> Task {
    Task::Use(set.to_vec())
}

fn moves(change: Change) -> Task {
    Task::Move(change)
}

/// Two users propose different sets to three deciders: one is decided, and
/// one user swaps. With one loss of state, at any point, the same holds.
#[test]
fn two_users_agree_on_one_first_set() {
    let m = PartsModel {
        progress_every: 64,
        ..PartsModel::new(3, &[1, 2, 3], vec![uses(&[1, 2]), uses(&[3])])
    };
    let reached = ["every task ends", "a user finds the value of another"];
    check("two users, three deciders", &m, &reached);
    let m = PartsModel {
        losses: 1,
        max_round: if nightly() { 2 } else { 1 },
        ..m
    };
    let reached = ["every task ends", "a decider recovers"];
    check("two users, three deciders, one loss of state", &m, &reached);
}

/// A part that two decide for grows to three while a user decides a name
/// and another reads it.
#[test]
fn a_part_that_grows_keeps_every_vote() {
    let tasks = vec![uses(&[1]), Task::Read, moves(Change::Add(3))];
    let m = PartsModel {
        progress_every: 64,
        max_round: 1,
        ..PartsModel::new(3, &[1, 2], tasks)
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a move decides a lone vote",
        "a decider catches up",
        "a read finds a name never used",
    ];
    check("a user and a read, two deciders and a third", &m, &reached);
}

/// The founder decides alone, and two workers join: its two moves race, and
/// one mover may be killed at any step.
#[test]
fn a_founder_is_joined_by_two() {
    let tasks = vec![uses(&[1]), moves(Change::Add(2)), moves(Change::Add(3))];
    let m = PartsModel {
        kills: 1,
        max_round: if nightly() { 2 } else { 1 },
        progress_every: 64,
        ..PartsModel::new(3, &[1], tasks)
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a user completes a move",
    ];
    check("a user, the founder, and two that join", &m, &reached);
}

/// One of two deciders leaves in good order while two users decide a name,
/// and either decider may lose its state while the other knows its own.
#[test]
fn a_decider_leaves_in_good_order() {
    let tasks = vec![uses(&[1]), uses(&[2]), moves(Change::Leave(2))];
    let m = PartsModel {
        losses: 1,
        max_round: 1,
        progress_every: 64,
        ..PartsModel::new(2, &[1, 2], tasks)
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a decider recovers",
    ];
    check("two users, one of two deciders leaves", &m, &reached);
}

/// A decider is replaced while a user decides a name, and a decider loses
/// its state.
#[test]
fn a_decider_is_replaced() {
    let tasks = vec![uses(&[1]), moves(Change::Swap(3, 4))];
    let m = PartsModel {
        losses: 1,
        max_round: 1,
        progress_every: 64,
        ..PartsModel::new(4, &[1, 2, 3], tasks)
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a decider recovers",
        "a decider catches up",
    ];
    check("a user, one of three deciders replaced", &m, &reached);
}

/// A group of five: the part grows from its founder to three deciders, one
/// of whom is replaced, and one leaves.
fn long() -> PartsModel {
    PartsModel {
        faults: 3,
        losses: 2,
        kills: 1,
        max_round: 6,
        progress_every: 16,
        ..PartsModel::new(
            5,
            &[1],
            vec![
                uses(&[1]),
                uses(&[2, 3]),
                Task::Read,
                moves(Change::Add(2)),
                moves(Change::Add(3)),
                moves(Change::Swap(1, 4)),
                moves(Change::Leave(2)),
            ],
        )
    }
}

/// The same from three deciders, of whom two are replaced.
fn replaced() -> PartsModel {
    PartsModel {
        start: vec![1, 2, 3],
        tasks: vec![
            uses(&[1]),
            uses(&[4, 5]),
            uses(&[3]),
            Task::Read,
            moves(Change::Swap(1, 4)),
            moves(Change::Swap(2, 5)),
        ],
        ..long()
    }
}

#[test]
fn random_runs_keep_the_laws() {
    let reached = [
        "a move carries a decided set",
        "a move decides a lone vote",
        "a decider recovers",
        "a decider catches up",
        "a user completes a move",
        "a read finds a name never used",
        "a user finds the value of another",
    ];
    walk("from the founder to three and back", &long(), 1, &reached);
    walk("two of three deciders replaced", &replaced(), 2, &reached);
}

/// The orders of the review: a vote that one decider holds is dropped, and
/// the set it was for comes back.
#[test]
fn a_dropped_vote_is_found() {
    finds(replaced(), PartsMutant::DropMinority, LINEAR);
    finds(replaced(), PartsMutant::DecidedOnly, LINEAR);
}

#[test]
fn a_decider_that_counts_itself_is_found() {
    finds(replaced(), PartsMutant::CountItself, LINEAR);
}

#[test]
fn a_set_used_undecided_is_found() {
    finds(replaced(), PartsMutant::UseUndecided, LINEAR);
}

#[test]
fn an_answer_before_the_store_is_found() {
    finds(replaced(), PartsMutant::AnswerBeforeStore, LINEAR);
}

#[test]
fn a_frozen_decider_that_votes_is_found() {
    finds(replaced(), PartsMutant::FrozenVotes, LINEAR);
}

#[test]
fn an_answer_lost_with_the_state_is_found() {
    finds(replaced(), PartsMutant::NoVoid, LINEAR);
}

#[test]
fn an_install_before_the_decision_is_found() {
    finds(
        replaced(),
        PartsMutant::EarlyInstall,
        "a number has one set of deciders",
    );
}

/// One of three deciders took no part in the move that added the third. The
/// second voted with the third, and goes back without its state.
#[test]
fn a_recovery_that_misses_a_seal_is_found() {
    let tasks = vec![uses(&[1]), uses(&[2]), moves(Change::Add(3))];
    let m = PartsModel {
        losses: 1,
        max_round: 6,
        ..PartsModel::new(3, &[1, 2], tasks)
    };
    finds(m, PartsMutant::UnreadSeal, LINEAR);
}

/// The only next decider that was installed loses its state, and the one
/// that sealed the move has forgotten the part.
#[test]
fn a_part_forgotten_too_early_is_found() {
    let tasks = vec![uses(&[1]), moves(Change::Swap(2, 4))];
    let m = PartsModel {
        losses: 1,
        max_round: 6,
        progress_every: 1,
        ..PartsModel::new(4, &[1, 2, 3], tasks)
    };
    finds(m, PartsMutant::EarlyRetire, PROGRESS);
}

#[test]
fn an_install_taken_again_is_found() {
    finds(replaced(), PartsMutant::InstallAgain, LINEAR);
}

#[test]
fn a_lone_word_for_never_is_found() {
    finds(replaced(), PartsMutant::LoneNever, LINEAR);
}

/// Deciders that keep their first vote never decide two sets. Only the
/// check that everything can end finds them.
#[test]
fn votes_that_block_a_name_are_found() {
    finds(replaced(), PartsMutant::StickyVote, PROGRESS);
}
