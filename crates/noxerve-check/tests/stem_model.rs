//! Model checks of the stem set's keepers with Stateright: one proposer or
//! two with different sets agree on one change.
//!
//! Every order of every message is explored. With `NOXERVE_MODEL_FAULTS`
//! at 1 or more (the protocol checks), that budget of lost and duplicated
//! messages is explored too, one of which may be a keeper that loses its
//! state. Each planted bug breaks a rule of the design, and the model
//! finds it.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::stem_model::{Action, StemModel, StemMutant, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const ONE_SET: &str = "every certificate of a slot names one set";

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

/// Two proposers with different sets agree on one, with the fault budget.
#[test]
fn two_proposers_agree_one_stem_change() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let faults = faults();
    let m = StemModel {
        faults,
        amnesia: faults.min(1),
        bids: 2,
        ..StemModel::new(&[1, 2])
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_dfs().join();
    eprintln!(
        "stem model, {faults} faults: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    if let Some(path) = c.discovery(ONE_SET) {
        panic!("counterexample:\n{}", trace(&m, path));
    }
    assert!(c.discovery("a change is certified").is_some());
}

fn finds_a_bug(m: StemModel) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([ONE_SET].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(ONE_SET).unwrap_or_else(|| {
        panic!(
            "{:?}: no counterexample to \"{ONE_SET}\" in {} states",
            m.mutant,
            c.state_count()
        )
    });
    eprintln!(
        "stem model, {:?}: breaks \"{ONE_SET}\" after {} states:\n{}",
        m.mutant,
        c.state_count(),
        trace(&m, path)
    );
}

/// A change certified by one keeper: two proposers certify two sets.
#[test]
fn a_change_by_fewer_than_a_quorum_of_keepers_is_found() {
    finds_a_bug(StemModel {
        mutant: StemMutant::NonQuorumChange,
        ..StemModel::new(&[1, 2])
    });
}

/// A keeper that lost its state and votes again: a later ballot finds
/// nothing accepted, and certifies another set.
#[test]
fn a_keeper_that_lost_its_state_and_votes_is_found() {
    finds_a_bug(StemModel {
        faults: 1,
        amnesia: 1,
        mutant: StemMutant::AmnesiacKeeperVotes,
        ..StemModel::new(&[1, 2])
    });
}
