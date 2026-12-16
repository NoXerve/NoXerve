//! Model checks of the lease with Stateright, over the real voter and
//! candidate.
//!
//! The bounds: three voters, two candidates, faults during the first three
//! ticks and a run of twelve, three clock-rate assignments. The fault budget
//! is 3 here; `NOXERVE_MODEL_FAULTS` changes it (the nightly run uses 4).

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
    let m = LeaseModel::new(CALM_BY, faults(), 1);
    assert!(m.rho_bound() >= 1.0, "the clocks must be within the bound");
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
        "one holder at a time",
        "tokens grow from tenure to tenure",
        "the sink never takes an older token",
        "calm leads to a holder",
        "a holder keeps the lease while calm",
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

/// The open finding recorded by the model: a holder whose majority keeps
/// renewing it stops at once when a voter outside that majority voted for
/// a newer token in a rival's attempt that could not win. It takes three
/// faults before calm, so the default budget does not reach it.
#[test]
fn a_failed_rival_attempt_stops_a_calm_holder() {
    let m = LeaseModel {
        clocks: LeaseModel::new(CALM_BY, 3, 1).clocks[1..2].to_vec(),
        liveness: false,
        ..LeaseModel::new(CALM_BY, 3, 1)
    };
    let name = "a failed rival attempt stops a calm holder";
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("the finding is still there");
    eprintln!("{name}:\n{}", trace(&m, path));
}

#[test]
fn a_clock_outside_the_bound_breaks_safety() {
    // Clocks 30% off, where the lease's timing covers 14%: the voters'
    // fast, the first candidate's slow. Two lost renewals are enough.
    let m = LeaseModel {
        liveness: false,
        clocks: LeaseModel::new(CALM_BY, 2, 3).clocks[1..2].to_vec(),
        ..LeaseModel::new(CALM_BY, 2, 3)
    };
    assert!(m.rho_bound() < 3.0);
    let name = "one holder at a time";
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c.discovery(name).expect("two holders at once");
    eprintln!("{name}, clocks 30% off:\n{}", trace(&m, path));
}

/// The bug of a voter that missed a grant: it refused the holder's renewals
/// as superseded, and any refused renewal stopped the holder, so the lease
/// was lost with nothing failed. Planted back in the voter's adapter, it
/// must be found; without it, `the_lease_is_safe_and_live` passes.
#[test]
fn the_missed_grant_bug_is_found() {
    let m = LeaseModel {
        mutant: Mutant::MissedGrant,
        clocks: LeaseModel::new(CALM_BY, 1, 1).clocks[..1].to_vec(),
        ..LeaseModel::new(CALM_BY, 1, 1)
    };
    let name = "a holder keeps the lease while calm";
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
    assert!(trace.contains("LOSE") && trace.contains("Renew"));
}
