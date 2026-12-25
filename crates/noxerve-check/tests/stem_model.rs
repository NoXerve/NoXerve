//! Model checks of the stem set with Stateright: a change agreed by three
//! keepers, by one proposer or two with different sets, and first uses of
//! one key before and after it.
//!
//! Every order of every message is explored. Without faults, each proposer
//! alone runs with both first uses, and the two proposers run without
//! them. With `NOXERVE_MODEL_FAULTS` at 1 or more (the protocol checks),
//! the first two get that budget of lost and duplicated messages, one of
//! which may be a keeper that loses its state, and the two proposers run
//! with both first uses as well.
//!
//! Each planted bug breaks a rule of the design, and the model finds it.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::stem_model::{Action, StemModel, StemMutant, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(0)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &StemModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

const ALWAYS: [&str; 2] = [
    "every certificate of an epoch names one set",
    "a key has at most one first set",
];

/// Checks `m` in full, depth first: no property fails that must always
/// hold, and the `sometimes` properties named are reached.
fn check(what: &str, m: StemModel, reached: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_dfs().join();
    eprintln!(
        "stem model, {what}, {} faults: {} states ({} unique), depth {}, {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    let failed: Vec<_> = ALWAYS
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

/// Finds a counterexample in `m` to the property `name`.
fn finds_a_bug(m: StemModel, name: &'static str) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("the model finds the planted bug");
    eprintln!("{:?}:\n{}", m.mutant, trace(&m, path));
}

fn with_faults(m: StemModel) -> StemModel {
    let faults = faults();
    StemModel {
        faults,
        amnesia: faults.min(1),
        ..m
    }
}

/// Two proposers with different sets agree on one, and the change
/// completes.
#[test]
fn a_change_agrees_one_set() {
    check(
        "two proposers",
        with_faults(StemModel::new(&[1, 2], [false, false])),
        &["a change completes"],
    );
}

/// A first use before the change and one after it take one set, whichever
/// set the change gives: one that takes worker 4 in, and one that also
/// drops worker 3.
#[test]
fn first_uses_across_a_change_take_one_set() {
    let reached = [
        "a first use completes at epoch 1",
        "a first use completes at epoch 2",
        "a change completes",
        "a pin is pushed",
        "a newcomer resolves the key by asking",
    ];
    for p in [1, 2] {
        check(
            &format!("proposer {p} and two first uses"),
            with_faults(StemModel::new(&[p], [true, true])),
            &reached,
        );
    }
}

/// Both at once: two proposers, and two first uses. Run by the protocol
/// checks, which set `NOXERVE_MODEL_FAULTS`.
#[test]
fn two_proposers_and_two_first_uses() {
    if std::env::var("NOXERVE_MODEL_FAULTS").is_err() {
        eprintln!("skipped: run with NOXERVE_MODEL_FAULTS");
        return;
    }
    check(
        "two proposers and two first uses",
        with_faults(StemModel::new(&[1, 2], [true, true])),
        &["a first use completes at epoch 2", "a change completes"],
    );
}

/// A worker that takes a first use at epoch 1 after it learned of epoch 2
/// lets a first use at 2, resolved by asking it, take another set.
#[test]
fn a_first_use_after_the_freeze_is_found() {
    finds_a_bug(
        StemModel {
            mutant: StemMutant::FirstUseAfterFreeze,
            ..StemModel::new(&[1], [true, true])
        },
        ALWAYS[1],
    );
}

/// A change certified by one keeper: two proposers certify two sets.
#[test]
fn a_change_by_fewer_than_a_quorum_of_keepers_is_found() {
    finds_a_bug(
        StemModel {
            mutant: StemMutant::NonQuorumChange,
            ..StemModel::new(&[1, 2], [false, false])
        },
        ALWAYS[0],
    );
}

/// A keeper that lost its state and votes again: a later ballot finds
/// nothing accepted, and certifies another set.
#[test]
fn a_keeper_that_lost_its_state_and_votes_is_found() {
    finds_a_bug(
        StemModel {
            faults: 1,
            amnesia: 1,
            mutant: StemMutant::AmnesiacKeeperVotes,
            ..StemModel::new(&[1, 2], [false, false])
        },
        ALWAYS[0],
    );
}

/// A carry that skips a pin: the newcomer, told that the change is
/// complete, takes a first use on a key used at epoch 1.
#[test]
fn a_carry_that_skips_a_pin_is_found() {
    finds_a_bug(
        StemModel {
            mutant: StemMutant::CarrySkipsPin,
            ..StemModel::new(&[1], [true, true])
        },
        ALWAYS[1],
    );
}
