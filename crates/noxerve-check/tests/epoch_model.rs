//! Model checks of the epoch counter with Stateright, over the real
//! replicas, operations and recovery: three replicas and two or three
//! clients.
//!
//! Every order of every request is explored in small runs: an increment
//! against a read, with a budget of faults (lost requests and replies,
//! duplicates, restarts, of which one may lose a replica's state), and a
//! compare-and-set against a read without faults. With
//! `NOXERVE_MODEL_FAULTS` at 1 or more (the nightly run), the first gets
//! that budget, and the compare-and-set runs against an increment instead
//! (31 million different states with one fault, and 13 million).
//!
//! Longer runs, with five operations and three faults, and three clients
//! with two compare-and-sets and three reads, are explored by random walks:
//! `NOXERVE_MODEL_STATES` states for each (5 million by default; the nightly
//! run takes 300 million).

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::epoch_model::{Action, EpochModel, EpochMutant, Msg, Script, World};
use noxerve_placement::WorkerId;
use noxerve_replication::epoch::EpochRequest;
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
/// properties named are reached. Depth first: it keeps the states of the
/// paths it is on, and of every other only a fingerprint, where breadth
/// first keeps every state that waits, more than a CI runner's memory holds.
fn check(what: &str, m: EpochModel, reached: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_dfs().join();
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
    // Two compare-and-sets race while a third client reads, and replicas
    // lose their state twice: a recovered replica adopts an epoch that a
    // passed round stored on one replica only.
    walk(
        "three clients, compare-and-sets and reads, 3 faults",
        EpochModel {
            max_number: 3,
            ..EpochModel::new(
                [
                    vec![Script::AdvanceIf, Script::Read],
                    vec![Script::AdvanceIf],
                    vec![Script::Read, Script::Read],
                ],
                3,
                2,
            )
        },
        3,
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

/// Takes the one action of `w` that `pick` chooses.
fn take(m: &EpochModel, w: &World, pick: impl Fn(&Action) -> bool) -> World {
    let mut actions = Vec::new();
    m.actions(w, &mut actions);
    let action = actions
        .into_iter()
        .find(|a| pick(a))
        .unwrap_or_else(|| panic!("no such action in {}", m.describe(w)));
    m.next_state(w, action).expect("a next state")
}

/// Delivers the request of kind `kind` from `from` to `to`.
fn deliver(
    from: WorkerId,
    to: WorkerId,
    kind: fn(&EpochRequest) -> bool,
) -> impl Fn(&Action) -> bool {
    move |a| {
        matches!(a, Action::Deliver(e)
            if e.from == from && e.to == to && matches!(&e.msg, Msg::Request(r) if kind(r)))
    }
}

/// Runs the history where a replica adopts, in a recovery, an epoch that
/// a passed round stored on one replica only, and a read then asks that
/// replica and the one that holds the epoch; returns whether the history
/// keeps the counter's laws.
fn adoption_run(mutant: EpochMutant) -> bool {
    let prepare = |r: &EpochRequest| matches!(r, EpochRequest::Prepare { .. });
    let store = |r: &EpochRequest| matches!(r, EpochRequest::Store { .. });
    let recover = |r: &EpochRequest| matches!(r, EpochRequest::Recover { .. });
    let query = |r: &EpochRequest| matches!(r, EpochRequest::Query { .. });
    let m = EpochModel {
        mutant,
        max_number: 1,
        ..EpochModel::new(
            [
                vec![Script::AdvanceIf],
                vec![Script::AdvanceIf],
                vec![Script::Read],
            ],
            1,
            1,
        )
    };
    let mut w = m.init_states().remove(0);
    let mut go = |pick: &dyn Fn(&Action) -> bool| w = take(&m, &w, pick);
    // Client 10 swaps from zero: replicas 1 and 2 promise, and only
    // replica 2 stores (1, 10, 1).
    go(&|a| *a == Action::Start(10));
    go(&deliver(10, 1, prepare));
    go(&deliver(10, 2, prepare));
    go(&deliver(10, 2, store));
    // Client 20 swaps from zero under (1, 20, 1): replicas 1 and 3, which
    // accepted nothing, promise.
    go(&|a| *a == Action::Start(20));
    go(&deliver(20, 1, prepare));
    go(&deliver(20, 3, prepare));
    // Replica 3 loses its state and recovers from replicas 1 and 2: it
    // adopts (1, 10, 1), and the promise to client 20.
    go(&|a| *a == Action::Forget(3));
    go(&deliver(3, 1, recover));
    go(&deliver(3, 2, recover));
    // Client 30 reads from replicas 2 and 3.
    go(&|a| *a == Action::Start(30));
    go(&deliver(30, 2, query));
    go(&deliver(30, 3, query));
    // Client 20's round stores (1, 20, 1) on replicas 1 and 3, and swaps.
    go(&deliver(20, 1, store));
    go(&deliver(20, 3, store));
    let laws = &m.properties()[0];
    assert_eq!(laws.name, SAFETY[0]);
    (laws.condition)(&m, &w)
}

/// Counting an epoch a replica adopted in a recovery as held breaks the
/// laws: a read returns an epoch that was never the value. The random
/// walks over three clients find this bug; this run shows the history.
#[test]
fn an_adopted_epoch_must_not_count_as_held() {
    assert!(adoption_run(EpochMutant::None));
    assert!(!adoption_run(EpochMutant::CountAdopted));
}
