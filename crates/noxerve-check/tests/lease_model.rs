//! Model checks of the lease with Stateright, over the real voter and
//! candidate.
//!
//! The bounds: three voters, two candidates, faults during the first three
//! rounds and fourteen more after them. The fault budget is 3 here;
//! `NOXERVE_MODEL_FAULTS` changes it (the nightly run uses 4).

use std::time::Instant;

use noxerve_check::Mutant;
use noxerve_check::lease_model::{LeaseModel, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

const CALM_BY: u64 = 3;

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(3)
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// The steps of a path, one line each, with the state after it.
fn trace(m: &LeaseModel, path: Path<World, noxerve_check::lease_model::Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {}\n", m.describe_action(&a));
        }
    }
    out
}

#[test]
fn the_lease_is_safe_and_live() {
    let m = LeaseModel::new(CALM_BY, faults());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "lease model, {} faults: {} states ({} unique), depth {}, {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    let failed: Vec<_> = [
        "each epoch has one holder",
        "epochs grow from tenure to tenure",
        "the sink never takes an older token",
        "once calm, some candidate holds",
        "once calm, no holder is superseded unless declared dead",
    ]
    .into_iter()
    .filter_map(|name| Some((name, c.discovery(name)?)))
    .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    assert!(
        c.discovery("a second tenure").is_some(),
        "the model is vacuous"
    );
}

/// A planted bug: a voter answers a grant before it stores it, and the
/// write is lost. Two candidates then hold one epoch: the safety
/// properties are not vacuous.
#[test]
fn an_answer_before_the_store_is_found() {
    let m = LeaseModel {
        mutant: Mutant::AnswerBeforeStore,
        liveness: false,
        ..LeaseModel::new(CALM_BY, 1)
    };
    let name = "each epoch has one holder";
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("one epoch, two holders");
    eprintln!("{name}, answered before stored:\n{}", trace(&m, path));
}

/// A planted bug: a voter that missed a grant refuses the holder's
/// confirms, and any refused confirm stops the holder, so the lease is lost
/// with nothing failed. Planted back in the voter's adapter, it
/// must be found; without it, `the_lease_is_safe_and_live` passes.
#[test]
fn the_missed_grant_bug_is_found() {
    let m = LeaseModel {
        mutant: Mutant::MissedGrant,
        ..LeaseModel::new(CALM_BY, 1)
    };
    let name = "once calm, no holder is superseded unless declared dead";
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("the planted bug is found");
    let trace = trace(&m, path);
    eprintln!("{name}, with the missed-grant bug:\n{trace}");
    assert!(trace.contains("LOSE") && trace.contains("Confirm"));
}
