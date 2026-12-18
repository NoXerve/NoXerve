//! Model checks of a move of a hold's voter set with Stateright, over the
//! real voter, candidate, mover and fence.
//!
//! The bounds: a hold used by one voter, held by one candidate while
//! another contends, two movers to sets of three, and a run of rounds
//! enough for both to move and the hold to change holders on the new set;
//! and the same for a hold used by three voters, which moves to five.
//! The fault budget is 1 here; `NOXERVE_MOVE_FAULTS` changes it.

use std::time::Instant;

use noxerve_check::Mutant;
use noxerve_check::move_model::{Action, MoveModel, World};
use stateright::{Checker, Model, Path};

const HORIZON: u64 = 9;

fn faults() -> u8 {
    std::env::var("NOXERVE_MOVE_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MOVE_FAULTS is a number"))
        .unwrap_or(1)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &MoveModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

const SAFETY: [&str; 7] = [
    "each epoch has one holder",
    "a frozen voter votes on nothing",
    "a set moves to one set",
    "a set freezes for one that can vote",
    "the sink never takes an older epoch",
    "the sink takes one holder per epoch",
    "the sink takes a new set's certificate only after the moves",
];

fn check(m: &MoveModel, reached: &[&'static str]) {
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "move model, {} faults: {} states ({} unique), depth {}, {:.1?}",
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
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    let missed: Vec<_> = reached
        .iter()
        .filter(|name| c.discovery(name).is_none())
        .collect();
    assert!(missed.is_empty(), "never reached: {missed:?}");
}

/// Two movers move the hold from one voter to the same three, under
/// competing ballots, while its holder holds it and another candidate
/// contends: no epoch is held twice; the voter in both sets, frozen on the
/// old one, is installed on the new one; the holder's confirm during the
/// freeze is refused with `Moving`; the holder confirms its epoch on the
/// new set; and the sink, pinned to the old voter, refuses a certificate
/// of the new set until it took the moves.
#[test]
fn a_hold_moves_from_one_voter_to_three_with_one_holder_per_epoch() {
    let m = MoveModel::new(&[1, 2, 3], HORIZON, faults());
    check(
        &m,
        &[
            "the hold moved",
            "a voter frozen on the old set is installed on the new one",
            "a mover is outbid",
            "a confirm is refused with Moving",
            "the holder confirms on the new set",
            "a new epoch on the new set",
            "the sink refuses a new set's certificate, then takes one",
        ],
    );
}

/// Two movers move the hold from one voter to two different sets of
/// three, under competing ballots: the set moves to one of them alone,
/// and no epoch is held twice.
#[test]
fn two_movers_with_different_sets_move_the_hold_to_one() {
    let m = MoveModel::new(&[1, 2, 4], HORIZON, faults());
    check(&m, &["the hold moved", "a mover is outbid"]);
}

/// The set that moves has three voters, and a majority of them decides: one
/// may miss the freeze or the seal, and two movers with different sets may
/// each reach some of them first. The hold moves to one set alone, and no
/// epoch is held twice.
#[test]
fn a_hold_moves_from_three_voters_to_one_set_of_more() {
    let m = MoveModel::of_three(&[1, 2, 3, 4], HORIZON, faults());
    check(
        &m,
        &[
            "the hold moved",
            "a voter frozen on the old set is installed on the new one",
            "a mover is outbid",
            "a confirm is refused with Moving",
            "the holder confirms on the new set",
            "a new epoch on the new set",
        ],
    );
}

/// The voters that join the set come back without their state, told of the
/// old set only, and each has to recover before it votes: the hold moves
/// all the same, and not before a quorum of the new set can vote.
#[test]
fn a_hold_moves_to_voters_that_lost_their_state() {
    let m = MoveModel {
        joiners_lost: true,
        ..MoveModel::new(&[1, 2, 3], HORIZON, faults())
    };
    let reached = [
        "the hold moved",
        "a voter recovered",
        "the holder confirms on the new set",
        "a new epoch on the new set",
    ];
    check(&m, &reached);
}

/// Voters lose their state at any point of a move, one after another, and
/// hear of the old set only: each finds the set it belongs to, and no epoch
/// is held twice.
#[test]
fn voters_that_lose_their_state_around_a_move_find_their_set() {
    let m = MoveModel {
        losses: 2,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 0)
    };
    check(
        &m,
        &[
            "the hold moved",
            "a voter recovered",
            "a new epoch on the new set",
        ],
    );
}

/// A planted bug: a voter that has not recovered says that it can vote.
/// The old set is frozen for a new one that has no quorum.
#[test]
fn a_move_to_voters_that_cannot_vote_is_found() {
    let m = MoveModel {
        mutant: Mutant::UnreadyMove,
        joiners_lost: true,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let path = c
        .discovery("a set freezes for one that can vote")
        .expect("a freeze for a set that cannot vote is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: a voter that recovers does not see the move that the old
/// set sealed, so it does not read the new set, where it voted. The epoch
/// it granted there is granted again.
#[test]
fn a_recovery_that_misses_a_sealed_move_is_found() {
    let m = MoveModel {
        mutant: Mutant::UnreadSeal,
        losses: 1,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let path = c
        .discovery("each epoch has one holder")
        .expect("an epoch held twice is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: a voter that promised a move still grants and confirms
/// on its old set. The model finds it.
#[test]
fn a_frozen_voter_that_votes_is_found() {
    let m = MoveModel {
        mutant: Mutant::FrozenVoter,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let path = c
        .discovery("a frozen voter votes on nothing")
        .expect("the frozen voter's vote is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: an install that does not raise the new voters' epochs to
/// the move's floor. A candidate on the new set is granted the epoch the
/// holder holds: the model finds it.
#[test]
fn a_move_without_its_floor_is_found() {
    let m = MoveModel {
        mutant: Mutant::MoveWithoutFloor,
        ..MoveModel::new(&[1, 2, 3], HORIZON, 1)
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let path = c
        .discovery("each epoch has one holder")
        .expect("an epoch held twice is found");
    eprintln!("{}", trace(&m, path));
}
