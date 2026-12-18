//! Model checks of the register with Stateright, over the real replicas,
//! operations and recovery: three replicas and two or three clients.
//!
//! Every order of every request is explored in small runs, with one fault
//! (a lost request or reply, a duplicate, a failed store, or a restart,
//! which in some runs loses a replica's state): a write against a read; two
//! compare-and-sets; and a client whose view shrank to one replica, which
//! the pins send back to the whole set. A compare-and-set against a write
//! runs without faults, with room for the rounds to bid again. With
//! `NOXERVE_MODEL_FAULTS` at 2 or more (the nightly run), these runs get
//! that budget (about 11 million states each), and a write against a
//! compare-and-set, in that order, runs too.
//!
//! Longer runs are explored by random walks: `NOXERVE_MODEL_STATES` states
//! for each of three (2 million by default; the nightly run takes 60
//! million).
//!
//! A key that one replica used alone grows to all three as the other two
//! join: every order of a write on the one replica against a read or a
//! compare-and-set over three, with one fault, and longer runs by random
//! walks.
//!
//! Each planted bug ([`RegisterMutant`]) is found in a small run.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::register_model::{
    Action, LateMessages, RegisterModel, RegisterMutant, Script, World,
};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn faults() -> Option<u8> {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
}

fn states() -> usize {
    std::env::var("NOXERVE_MODEL_STATES")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_STATES is a number"))
        .unwrap_or(2_000_000)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &RegisterModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

const SAFETY: [&str; 8] = [
    "the history is linearizable",
    "no replica's promise or tag goes down",
    "a replica without its state answers nothing",
    "a decided growth is not outbid",
    "no growth waits for a dead one for ever",
    "a set moves once, with one value",
    "only a decided growth moves a replica",
    "a replica keeps nothing of a set it left",
];

fn failures(m: &RegisterModel, c: &impl Checker<RegisterModel>) {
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
/// properties named are reached. Depth first: the states still to visit,
/// each several kilobytes, stay few, and of those visited only a
/// fingerprint is kept.
fn check(what: &str, m: RegisterModel, reached: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_dfs().join();
    eprintln!(
        "register model, {what}, {} faults: {} states ({} unique), depth {}, {:.1?}",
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
fn walk(what: &str, m: RegisterModel, seed: u64) {
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(states())
        .target_max_depth(150)
        .spawn_simulation(seed, LateMessages)
        .join();
    eprintln!(
        "register model, random walks, {what}: {} states, {:.1?}",
        c.state_count(),
        start.elapsed()
    );
    failures(&m, &c);
}

/// The nightly budget, if one is set.
fn nightly() -> Option<u8> {
    faults().filter(|&f| f > 1)
}

#[test]
fn writes_and_reads_are_linearizable() {
    let faults = nightly().unwrap_or(1);
    check(
        "a write and a read",
        RegisterModel {
            max_number: 2,
            ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], faults, 1)
        },
        &["every operation completes", "a recovery completes"],
    );
}

#[test]
fn compare_and_sets_are_linearizable() {
    let all = [
        "every operation completes",
        "a compare-and-set swaps",
        "a compare-and-set mismatches",
    ];
    // Two rounds from the same value: tags up to sequence 1, so the round
    // that loses ends by finding the other's value, not by bidding again.
    check(
        "two compare-and-sets",
        RegisterModel {
            max_number: 1,
            ..RegisterModel::new(
                [vec![Script::Cas], vec![Script::Cas]],
                nightly().unwrap_or(1),
                0,
            )
        },
        &all,
    );
    // A write against a round of Paxos, with room to bid again: a write
    // rejected by a promise goes on as a round of its own.
    check(
        "a compare-and-set and a write",
        RegisterModel {
            max_number: 2,
            ..RegisterModel::new([vec![Script::Cas], vec![Script::Write]], 0, 0)
        },
        &all,
    );
    if nightly().is_some() {
        check(
            "a write and a compare-and-set",
            RegisterModel {
                max_number: 2,
                ..RegisterModel::new([vec![Script::Write], vec![Script::Cas]], 0, 0)
            },
            &all,
        );
    }
}

/// A client whose view shrank to replica 1 alone is told the pinned set,
/// runs again on it, and the history stays linearizable.
#[test]
fn a_minority_view_runs_again_on_the_pinned_set() {
    let faults = nightly().unwrap_or(1);
    check(
        "a write, and a read from a shrunk view",
        RegisterModel {
            max_number: 2,
            shrunk: Some(1),
            ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], faults, 1)
        },
        &["every operation completes", "a recovery completes"],
    );
    check(
        "a write, and a compare-and-set from a shrunk view",
        RegisterModel {
            max_number: 1,
            shrunk: Some(1),
            ..RegisterModel::new([vec![Script::Write], vec![Script::Cas]], faults, 0)
        },
        &[
            "every operation completes",
            "a compare-and-set swaps",
            "a compare-and-set mismatches",
        ],
    );
}

#[test]
fn random_runs_are_linearizable() {
    let long = |scripts| RegisterModel {
        max_number: 5,
        ..RegisterModel::new(scripts, 3, 1)
    };
    walk(
        "writes, compare-and-sets and reads, 3 faults",
        long([
            vec![Script::Write, Script::Cas, Script::Read],
            vec![Script::Cas, Script::Read],
        ]),
        1,
    );
    walk(
        "three clients, compare-and-sets, a write and reads, 3 faults, 2 losses of state",
        RegisterModel {
            max_number: 4,
            ..RegisterModel::new(
                [
                    vec![Script::Cas, Script::Read],
                    vec![Script::Cas, Script::Cas],
                    vec![Script::Write, Script::Read],
                ],
                3,
                2,
            )
        },
        2,
    );
    walk(
        "a shrunk view, writes, a compare-and-set and reads, 3 faults",
        RegisterModel {
            shrunk: Some(1),
            ..long([
                vec![Script::Write, Script::Read],
                vec![Script::Cas, Script::Write, Script::Read],
            ])
        },
        3,
    );
}

/// A key that replica 1 used alone, with replicas 2 and 3 joined since
/// and caught up: a client still on replica 1 alone races one that places
/// the key over all three, which grows the set first. Every order, with
/// no fault: a growth adds a freeze, a seal and an install to every
/// operation, and every order of them with a fault is past any run's
/// budget. Faults in growth are the random walks' below.
#[test]
fn a_key_used_alone_grows_linearizably() {
    let joined = |scripts, max_number| RegisterModel {
        old: Some(1),
        max_number,
        ..RegisterModel::new(scripts, 0, 0)
    };
    check(
        "a key used alone, a write on it and a read over three",
        joined([vec![Script::Write], vec![Script::Read]], 1),
        &["every operation completes"],
    );
    if nightly().is_some() {
        // The compare-and-set bids once on each set.
        check(
            "a key used alone, a write on it and a compare-and-set over three",
            joined([vec![Script::Write], vec![Script::Cas]], 2),
            &["every operation completes"],
        );
    }
}

/// A key that replicas 1 and 2 used, with replica 3 joined since: its set
/// grows from two, so a growth's seals reach one replica before the other,
/// and a rival can freeze between them. Once both sealed under one ballot,
/// no growth outbids the decision. And a growth whose owner is killed, at
/// every step it can be at, holds up no other: those, which may wait for
/// it, all end.
#[test]
fn a_key_used_by_two_grows_once_and_outlives_the_owner_of_a_growth() {
    let pair = |scripts, max_number| RegisterModel {
        old: Some(2),
        kills: true,
        max_number,
        ..RegisterModel::new(scripts, 0, 0)
    };
    check(
        "a key used by two, two reads, one killed at any step",
        pair([vec![Script::Read], vec![Script::Read]], 1),
        &["every operation completes"],
    );
    if nightly().is_some() {
        check(
            "a key used by two, two reads, one killed at any step, ballots to 2",
            pair([vec![Script::Read], vec![Script::Read]], 2),
            &["every operation completes"],
        );
        check(
            "a key used by two, a write and a read, one killed at any step",
            pair([vec![Script::Write], vec![Script::Read]], 2),
            &["every operation completes"],
        );
    }
}

/// A wait that every look extends never ends once the owner is dead.
#[test]
fn a_wait_must_not_be_extended_for_ever() {
    finds(
        SAFETY[4],
        RegisterModel {
            old: Some(2),
            kills: true,
            mutant: RegisterMutant::RestlessLook,
            max_number: 6,
            ..RegisterModel::new([vec![Script::Read], vec![Script::Read]], 0, 0)
        },
    );
}

/// Replicas that hide their seal from a growth whose ballot is too low let
/// growths outbid each other although the move is decided. That takes three
/// growths, so random walks look for it.
#[test]
fn a_sealed_replica_must_show_its_record() {
    let m = RegisterModel {
        old: Some(2),
        mutant: RegisterMutant::HiddenSeal,
        max_number: 8,
        ..RegisterModel::new(
            [vec![Script::Read], vec![Script::Read], vec![Script::Read]],
            0,
            0,
        )
    };
    let c = m
        .checker()
        .threads(threads())
        .target_state_count(20_000_000)
        .target_max_depth(150)
        .finish_when(HasDiscoveries::AnyOf([SAFETY[3]].into()))
        .spawn_simulation(7, LateMessages)
        .join();
    assert!(
        c.discovery(SAFETY[3]).is_some(),
        "the model does not find the planted bug in {} states",
        c.state_count()
    );
}

#[test]
fn random_runs_of_growth_are_linearizable() {
    walk(
        "a key used by two, three clients, writes, compare-and-sets and reads, 3 faults",
        RegisterModel {
            old: Some(2),
            max_number: 8,
            ..RegisterModel::new(
                [
                    vec![Script::Write, Script::Read],
                    vec![Script::Cas, Script::Read],
                    vec![Script::Read, Script::Write],
                ],
                3,
                0,
            )
        },
        5,
    );
    walk(
        "a key used alone, three clients, writes, compare-and-sets and reads, 3 faults",
        RegisterModel {
            old: Some(1),
            max_number: 5,
            ..RegisterModel::new(
                [
                    vec![Script::Write, Script::Read],
                    vec![Script::Cas, Script::Read],
                    vec![Script::Read, Script::Write],
                ],
                3,
                0,
            )
        },
        4,
    );
}

/// Three clients over a set of three that grows to five: the first still
/// runs on the old set, as a worker that missed the install, and any one
/// may be killed in a growth.
fn three_to_five(faults: u8, amnesia: u8) -> RegisterModel {
    RegisterModel {
        replicas: 5,
        old: Some(3),
        kills: true,
        max_number: 8,
        ..RegisterModel::new(
            [
                vec![Script::Write, Script::Read],
                vec![Script::Write, Script::Read],
                vec![Script::Cas, Script::Read],
            ],
            faults,
            amnesia,
        )
    }
}

#[test]
fn random_runs_of_growth_from_three_to_five_are_linearizable() {
    walk(
        "a key used by three grows to five, 1 fault, one client killed",
        three_to_five(1, 0),
        8,
    );
    walk(
        "a key used by three grows to five, 2 faults, 1 loss of state, one client killed",
        three_to_five(2, 1),
        9,
    );
}

/// A replica loses its state while a key's set grows from two to three: it
/// may be one that sealed, whose copy of the record the next growth finds,
/// or one the install reached, which recovers on the new set. Every order
/// runs with the nightly protocol checks; the walks from three to five
/// replicas above also lose a replica's state.
#[test]
fn a_growth_outlives_a_loss_of_state() {
    if nightly().is_none() {
        return;
    }
    check(
        "a key used by two, a write and a read, one loss of state",
        RegisterModel {
            old: Some(2),
            max_number: 1,
            ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], 1, 1)
        },
        &["every operation completes", "a recovery completes"],
    );
}

/// Replicas lose their state one after another while the set grows: each
/// recovers before the next loses its own, with requests of either set still
/// on their way, also to one whose worker was told only of the old set.
#[test]
fn growths_outlive_states_lost_one_after_another() {
    walk(
        "a key used by two grows to three, 4 faults, 2 losses of state",
        two_to_three(4, 2),
        21,
    );
    walk(
        "a key used by three grows to five, 4 faults, 3 losses of state, one client killed",
        three_to_five(4, 3),
        22,
    );
}

/// Three clients over a set of two that grows to three.
fn two_to_three(faults: u8, amnesia: u8) -> RegisterModel {
    RegisterModel {
        old: Some(2),
        max_number: 8,
        ..RegisterModel::new(
            [
                vec![Script::Write, Script::Read],
                vec![Script::Cas, Script::Read],
                vec![Script::Read, Script::Write],
            ],
            faults,
            amnesia,
        )
    }
}

/// A replica that lost its state asks which sets there were, and of those
/// that know; it is recorded; and it begins with what they held. Each of
/// these left out loses a completed write.
#[test]
fn a_recovery_needs_each_of_its_steps() {
    for (mutant, seed) in [
        (RegisterMutant::UnreadSet, 31),
        (RegisterMutant::UnreadSeal, 33),
        (RegisterMutant::UnrecordedRecovery, 34),
        (RegisterMutant::EmptyStart, 35),
    ] {
        walks_find_any(
            &[SAFETY[0], SAFETY[1], SAFETY[5]],
            RegisterModel {
                mutant,
                ..two_to_three(3, 2)
            },
            seed,
        );
    }
}

/// Of five replicas two may have lost their state at once: the one that
/// recovers must not count the other among those it read.
#[test]
fn a_recovery_counts_only_replicas_that_know_their_state() {
    let five = |scripts, faults, mutant| RegisterModel {
        mutant,
        replicas: 5,
        max_number: 8,
        ..RegisterModel::new(scripts, faults, 2)
    };
    walk(
        "five replicas, 4 faults, 2 losses of state",
        five(
            [
                vec![Script::Write, Script::Read],
                vec![Script::Read, Script::Write],
            ],
            4,
            RegisterMutant::None,
        ),
        32,
    );
    walks_find_any(
        &[SAFETY[0], SAFETY[1]],
        five(
            [vec![Script::Write], vec![Script::Read]],
            2,
            RegisterMutant::BlindRecord,
        ),
        32,
    );
}

/// The old set serves every read and write while a growth waits for enough
/// of the new set to be ready. One that freezes the old set first holds up
/// everyone, once a worker of the new set lost its state with it.
#[test]
fn a_growth_waits_for_the_new_set_before_it_freezes_the_old_one() {
    walks_find_any(
        &[SAFETY[4]],
        RegisterModel {
            mutant: RegisterMutant::UnreadyGrowth,
            kills: true,
            ..two_to_three(2, 1)
        },
        36,
    );
}

/// Finds a counterexample to `property` in `m` by random walks.
fn walks_find(property: &'static str, m: RegisterModel, seed: u64) {
    walks_find_any(&[property], m, seed);
}

/// Finds a counterexample to one of `properties` in `m` by random walks.
fn walks_find_any(properties: &[&'static str], m: RegisterModel, seed: u64) {
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(40_000_000)
        .target_max_depth(150)
        .finish_when(HasDiscoveries::AnyOf(properties.iter().copied().collect()))
        .spawn_simulation(seed, LateMessages)
        .join();
    let found = |p: &&&'static str| c.discovery(p).is_some();
    let found = properties.iter().find(found);
    eprintln!(
        "{:?}, random walks: {} states, {:.1?}, against {found:?}",
        m.mutant,
        c.state_count(),
        start.elapsed()
    );
    assert!(
        found.is_some(),
        "the model does not find the planted bug {:?}",
        m.mutant
    );
}

/// A replica that takes a seal for an install: one that moves before the
/// growth is decided, and one that was installed and takes a late seal over
/// what it holds. Either loses a completed write some steps later.
#[test]
fn a_seal_moves_no_replica() {
    for (mutant, property) in [
        (RegisterMutant::SealMoves, SAFETY[6]),
        (RegisterMutant::LateSeal, SAFETY[1]),
    ] {
        walks_find(
            property,
            RegisterModel {
                mutant,
                ..three_to_five(1, 0)
            },
            11,
        );
    }
}

#[test]
fn a_growth_installs_only_what_a_write_quorum_sealed() {
    walks_find(
        SAFETY[6],
        RegisterModel {
            mutant: RegisterMutant::EarlyInstall,
            ..three_to_five(1, 0)
        },
        12,
    );
}

#[test]
fn a_recovery_takes_nothing_of_another_set() {
    walks_find(
        SAFETY[7],
        RegisterModel {
            mutant: RegisterMutant::ForeignFreeze,
            ..three_to_five(2, 1)
        },
        13,
    );
}

/// Replicas that join and answer before they learn the key's pin take the
/// set of all three, and a read completes on the two of them without
/// replica 1, which holds the write.
#[test]
fn a_joiner_must_learn_the_pin_first() {
    finds_a_bug(RegisterModel {
        old: Some(1),
        mutant: RegisterMutant::UnlearnedPin,
        ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], 0, 0)
    });
}

/// Finds a counterexample to linearizability in `m`.
fn finds_a_bug(m: RegisterModel) {
    finds(SAFETY[0], m);
}

/// Finds a counterexample to `property` in `m`.
fn finds(property: &'static str, m: RegisterModel) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([property].into()))
        .spawn_bfs()
        .join();
    let path = c
        .discovery(property)
        .expect("the model finds the planted bug");
    eprintln!(
        "{:?}, {} states, {:.1?}:\n{}",
        m.mutant,
        c.state_count(),
        start.elapsed(),
        trace(&m, path)
    );
}

/// Replicas that do not check pins let a client whose view shrank form a
/// quorum of one.
#[test]
fn a_minority_view_must_not_form_a_quorum() {
    finds_a_bug(RegisterModel {
        mutant: RegisterMutant::MinorityQuorum,
        shrunk: Some(1),
        ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], 0, 0)
    });
}

/// A replica that answers from nothing after losing its state loses a
/// completed write.
#[test]
fn a_replica_that_lost_its_state_must_recover_first() {
    finds_a_bug(RegisterModel {
        mutant: RegisterMutant::Amnesia,
        ..RegisterModel::new([vec![Script::Write], vec![Script::Read]], 1, 1)
    });
}

/// A write run a second time, with a new tag, after its first run took
/// effect and another write completed, brings its old value back.
#[test]
fn a_write_must_not_be_copied() {
    finds_a_bug(RegisterModel {
        mutant: RegisterMutant::CopiedWrite,
        ..RegisterModel::new(
            [
                vec![Script::Write],
                vec![Script::Read, Script::Write, Script::Read],
            ],
            0,
            0,
        )
    });
}

/// The corrected path of the bug above: a copy of a keyed write, after its
/// first run took effect and another write completed, goes through the
/// write's effect record and answers with the first run's outcome, so the
/// history stays linearizable, with a fault anywhere in the run.
#[test]
fn a_keyed_write_is_copied_safely() {
    check(
        "a copied keyed write, one fault",
        RegisterModel {
            copies: true,
            ..RegisterModel::new(
                [
                    vec![Script::Write],
                    vec![Script::Read, Script::Write, Script::Read],
                ],
                1,
                0,
            )
        },
        &["every operation completes"],
    );
}

/// A replica that starts over from an empty state when a store fails,
/// without a new incarnation, loses what it held.
#[test]
fn a_failed_store_must_keep_the_old_state() {
    finds_a_bug(RegisterModel {
        mutant: RegisterMutant::ForgottenPromise,
        ..RegisterModel::new([vec![Script::Write, Script::Read], vec![Script::Cas]], 1, 0)
    });
}
