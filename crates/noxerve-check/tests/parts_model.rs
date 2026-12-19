//! Model checks of how a name's first set is decided, with Stateright, over
//! the real deciders, decisions, moves and recoveries.
//!
//! Small runs explore every order of every request: each prints how many
//! states it has, and fails if it was cut off. Longer runs, with several
//! changes of the deciders, losses one after another, kills and lost
//! messages, are random walks: `NOXERVE_MODEL_STATES` states each (the
//! nightly run takes more), and 300,000 by default. From where a walk ends,
//! and from some of its states, everything has to end without further
//! faults, and the part has to open also with a worker cut off.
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
const MOST_STATES: usize = 30_000_000;

const LINEAR: &str = "the name's history is linearizable";
const PROGRESS: &str = "everything under way can end";

const OPENS: &str = "the part can be installed and open";

const SAFETY: [&str; 6] = [
    LINEAR,
    "a name has one first set",
    "a number has one set of deciders",
    "a decider without its state answers nothing",
    PROGRESS,
    OPENS,
];

fn env(name: &str) -> Option<usize> {
    let value = std::env::var(name).ok()?;
    Some(value.parse().expect("a number"))
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// The most memory this process used so far, where the system tells.
fn peak() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
    peak.map_or("unknown".into(), |p| p.trim().to_string())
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
    let m = &PartsModel {
        twins: true,
        ..m.clone()
    };
    let c = m.clone().checker().threads(threads());
    let c = c.target_state_count(MOST_STATES).spawn_dfs().join();
    eprintln!(
        "parts model, {what}: {} states ({} unique), depth {}, {:.1?}, peak memory {}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed(),
        peak()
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
        .target_state_count(40_000_000)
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

/// A part that `start` decides for among `workers`, and `tasks`, in which
/// no round is tried twice.
fn small(workers: u64, start: &[u64], tasks: Vec<Task>) -> PartsModel {
    PartsModel {
        max_round: 1,
        progress_every: 16,
        ..PartsModel::new(workers, start, tasks)
    }
}

// The sets proposed are no workers of the model: the deciders that nobody
// names then play the same part.

#[test]
fn two_users_propose_different_sets() {
    let m = small(3, &[1, 2, 3], vec![uses(&[11]), uses(&[12])]);
    let reached = ["every task ends", "a user finds the value of another"];
    check("two users, three deciders", &m, &reached);
}

#[test]
fn a_decider_loses_its_state_under_a_user() {
    let m = PartsModel {
        losses: 1,
        ..small(3, &[1, 2, 3], vec![uses(&[11])])
    };
    let reached = ["every task ends", "a decider recovers"];
    check("a user, three deciders, one loss", &m, &reached);
}

#[test]
fn two_deciders_become_three() {
    let m = small(3, &[1, 2], vec![uses(&[11]), moves(Change::Add(3))]);
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a move decides a lone vote",
        "a decider catches up",
    ];
    check("a user, two deciders and a third", &m, &reached);
}

#[test]
fn one_of_two_deciders_leaves() {
    let m = PartsModel {
        losses: 1,
        ..small(2, &[1, 2], vec![uses(&[11]), moves(Change::Leave(2))])
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a single decider is installed closed",
        "a decider recovers",
    ];
    check("a user, one of two leaves, one loss", &m, &reached);
}

#[test]
fn the_founder_is_replaced() {
    let m = PartsModel {
        losses: 1,
        ..small(2, &[1], vec![uses(&[11]), moves(Change::Swap(1, 2))])
    };
    let reached = [
        "every task ends",
        "a move carries a decided set",
        "a single decider is installed closed",
    ];
    check("a user, the founder replaced, one loss", &m, &reached);
}

#[test]
fn two_movers_add_to_the_founder() {
    let m = small(3, &[1], vec![moves(Change::Add(2)), moves(Change::Add(3))]);
    check("the founder, and two that join", &m, &["every task ends"]);
}

#[test]
fn one_of_three_deciders_is_replaced() {
    let m = small(4, &[1, 2, 3], vec![uses(&[11]), moves(Change::Swap(3, 4))]);
    let reached = ["every task ends", "a move carries a decided set"];
    check("a user, one of three deciders replaced", &m, &reached);
}

#[test]
fn a_replacement_meets_a_loss() {
    let m = PartsModel {
        losses: 1,
        ..small(4, &[1, 2, 3], vec![moves(Change::Swap(3, 4))])
    };
    let reached = ["every task ends", "a decider recovers"];
    check("one of three deciders replaced, one loss", &m, &reached);
}

#[test]
fn two_of_three_deciders_leave_at_once() {
    let m = PartsModel {
        losses: 1,
        ..small(3, &[1, 2, 3], vec![moves(Change::Only(1))])
    };
    let reached = ["every task ends", "a single decider is installed closed"];
    check(
        "two of three deciders leave at once, one loss",
        &m,
        &reached,
    );
}

/// How many states the next larger runs have: the same with second rounds,
/// with two users, with one more loss. It only prints.
#[test]
#[ignore = "it measures, and checks nothing that the others don't"]
fn sizes_of_larger_runs() {
    let one = || vec![uses(&[11])];
    let two = || vec![uses(&[11]), uses(&[12])];
    let with = |mut tasks: Vec<Task>, change| {
        tasks.push(moves(change));
        tasks
    };
    let rounds = |m| PartsModel { max_round: 2, ..m };
    let losses = |losses, m| PartsModel { losses, ..m };
    let leave = Change::Leave(2);
    let add = Change::Add(3);
    let swap = Change::Swap(3, 4);
    let all = [
        ("two users, 2 rounds", rounds(small(3, &[1, 2, 3], two()))),
        ("two users, a loss", losses(1, small(3, &[1, 2, 3], two()))),
        ("a user, 2 losses", losses(2, small(3, &[1, 2, 3], one()))),
        (
            "a user, 2 to 3, 2 rounds",
            rounds(small(3, &[1, 2], with(one(), add))),
        ),
        (
            "a user, 2 to 3, a loss",
            losses(1, small(3, &[1, 2], with(one(), add))),
        ),
        ("two users, 2 to 3", small(3, &[1, 2], with(two(), add))),
        (
            "a user, 2 to 1, 2 losses",
            losses(2, small(2, &[1, 2], with(one(), leave))),
        ),
        (
            "a user, 2 to 1, 2 rounds, a loss",
            rounds(losses(1, small(2, &[1, 2], with(one(), leave)))),
        ),
        (
            "two users, 2 to 1, a loss",
            losses(1, small(2, &[1, 2], with(two(), leave))),
        ),
        (
            "a user, swap of 3, a loss",
            losses(1, small(4, &[1, 2, 3], with(one(), swap))),
        ),
        (
            "swap of 3, 2 rounds, a loss",
            rounds(losses(1, small(4, &[1, 2, 3], with(vec![], swap)))),
        ),
    ];
    for (what, m) in all {
        let start = Instant::now();
        let m = PartsModel { twins: true, ..m };
        let c = m.clone().checker().threads(threads());
        let c = c.target_state_count(MOST_STATES).spawn_dfs().join();
        let (all, unique, took) = (c.state_count(), c.unique_state_count(), start.elapsed());
        let cut = if all < MOST_STATES { "" } else { ", cut off" };
        eprintln!(
            "parts model, size, {what}: {all} states ({unique} unique), {took:.1?}{cut}, peak memory {}",
            peak()
        );
        failures(&m, &c);
    }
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

/// Two deciders, of whom one leaves; the other is replaced; and both come
/// back.
fn alone() -> PartsModel {
    PartsModel {
        losses: 3,
        tasks: vec![
            uses(&[1]),
            uses(&[2]),
            Task::Read,
            moves(Change::Leave(2)),
            moves(Change::Swap(1, 3)),
            moves(Change::Add(2)),
        ],
        start: vec![1, 2],
        workers: 3,
        ..long()
    }
}

/// Two of three deciders leave at once.
fn only_one() -> PartsModel {
    PartsModel {
        tasks: vec![
            uses(&[1]),
            uses(&[2]),
            Task::Read,
            moves(Change::Only(1)),
            moves(Change::Only(4)),
        ],
        start: vec![1, 2, 3],
        workers: 4,
        ..alone()
    }
}

/// Five deciders, of whom two may be without their state at once. A part has
/// three at most; the machine takes any number.
fn five() -> PartsModel {
    PartsModel {
        losses: 2,
        max_round: 6,
        progress_every: 16,
        ..PartsModel::new(5, &[1, 2, 3, 4, 5], vec![uses(&[1]), uses(&[2])])
    }
}

/// Every worker may lose its state at any time, also the only one that
/// knows something: then the part may block, but nothing is decided twice.
fn any_loss(m: PartsModel) -> PartsModel {
    PartsModel {
        any_loss: true,
        losses: 4,
        progress_every: 0,
        ..m
    }
}

#[test]
fn random_runs_with_a_single_decider_keep_the_laws() {
    let reached = [
        "a move carries a decided set",
        "a single decider is installed closed",
        "a decider recovers",
        "a user completes a move",
    ];
    walk("two deciders, one, and two again", &alone(), 3, &reached);
    walk("three deciders, and one", &only_one(), 4, &reached);
}

#[test]
fn random_runs_with_any_loss_decide_nothing_twice() {
    let reached = ["a move carries a decided set", "a decider recovers"];
    let all = [
        ("long", long()),
        ("replaced", replaced()),
        ("alone", alone()),
    ];
    for (what, m) in all.into_iter().chain([("only one", only_one())]) {
        walk(&format!("any loss, {what}"), &any_loss(m), 5, &reached);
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
    walk(
        "five deciders, two lost",
        &five(),
        6,
        &["a decider recovers"],
    );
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
        progress_every: 4,
        ..PartsModel::new(4, &[1, 2, 3], tasks)
    };
    finds(m, PartsMutant::EarlyRetire, OPENS);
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

#[test]
fn a_single_decider_that_opens_early_is_found() {
    finds(alone(), PartsMutant::OpensEarly, LINEAR);
}

/// One of two deciders leaves while two users decide a name, and nothing
/// else happens but `losses` losses of state.
fn one_leaves(losses: u8) -> PartsModel {
    let tasks = vec![uses(&[1]), uses(&[2]), moves(Change::Leave(2))];
    PartsModel {
        losses,
        max_round: 6,
        ..PartsModel::new(2, &[1, 2], tasks)
    }
}

/// The worker that leaves loses what it stored of the hand-over, and so the
/// other goes back after a loss and is installed again. Then the first
/// permission comes.
#[test]
fn a_permission_for_an_earlier_lifetime_is_found() {
    finds(one_leaves(3), PartsMutant::EarlierLifetime, LINEAR);
}

#[test]
fn a_permission_of_one_that_lost_its_state_is_found() {
    finds(one_leaves(2), PartsMutant::VoidPermission, LINEAR);
}

#[test]
fn a_return_on_the_word_of_one_is_found() {
    finds(any_loss(only_one()), PartsMutant::LoneUnaware, LINEAR);
}

#[test]
fn a_hand_over_that_is_forgotten_is_found() {
    finds(alone(), PartsMutant::ForgetsHandOver, LINEAR);
}

/// One of two deciders is replaced. Only one of the next ones is installed
/// when the other old one recovers, and that one then loses its state.
#[test]
fn a_part_forgotten_on_one_word_is_found() {
    let m = PartsModel {
        losses: 2,
        max_round: 6,
        progress_every: 4,
        ..PartsModel::new(3, &[1, 2], vec![moves(Change::Swap(1, 3))])
    };
    finds(m, PartsMutant::ForgetsOnOneWord, OPENS);
}

/// A third decider joins two, and is the only one installed when it is cut
/// off.
#[test]
fn a_worker_behind_that_says_nothing_is_found() {
    let m = PartsModel {
        max_round: 6,
        progress_every: 4,
        ..PartsModel::new(3, &[1, 2], vec![uses(&[1]), moves(Change::Add(3))])
    };
    finds(m, PartsMutant::SilentBehind, OPENS);
}

/// A worker that recovers reads another, which then loses its state, and
/// with it that the first one did.
#[test]
fn an_answer_from_before_a_later_loss_is_found() {
    finds(five(), PartsMutant::OldAnswer, LINEAR);
}

/// The only next decider gets the state back that it lost after it was
/// handed the part.
#[test]
fn a_return_to_a_lost_lifetime_is_found() {
    let m = PartsModel {
        progress_every: 4,
        ..one_leaves(1)
    };
    finds(m, PartsMutant::StaleClose, PROGRESS);
}
