//! Model checks of the hold with Stateright, over the real voter and
//! candidate.
//!
//! The bounds: three voters, two candidates, faults during the first three
//! rounds and fourteen more after them. The fault budget is 3 here;
//! `NOXERVE_MODEL_FAULTS` changes it (the nightly run uses 4).

use std::time::Instant;

use noxerve_check::Mutant;
use noxerve_check::hold_model::{HoldModel, World};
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
fn trace(m: &HoldModel, path: Path<World, noxerve_check::hold_model::Action>) -> String {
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
fn the_hold_is_safe_and_live() {
    let m = HoldModel::new(CALM_BY, faults());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model, {} faults: {} states ({} unique), depth {}, {:.1?}",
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
        "two certificates for one epoch convict the liar alone",
        "the sink takes one holder per epoch",
        "the sink takes only certified epochs",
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
    let m = HoldModel {
        mutant: Mutant::AnswerBeforeStore,
        liveness: false,
        ..HoldModel::new(CALM_BY, 1)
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
/// confirms, and any refused confirm stops the holder, so the hold is lost
/// with nothing failed. Planted back in the voter's adapter, it
/// must be found; without it, `the_hold_is_safe_and_live` passes.
#[test]
fn the_missed_grant_bug_is_found() {
    let m = HoldModel {
        mutant: Mutant::MissedGrant,
        ..HoldModel::new(CALM_BY, 1)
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

/// Safety properties that must hold in `m`, and what is printed for each
/// counterexample.
const SAFETY: &[&str] = &[
    "a successor takes no handover behind its former holder",
    "the sink never takes an older token",
    "two certificates for one epoch convict the liar alone",
    "the sink takes one holder per epoch",
    "the sink takes only certified epochs",
];

/// Checks `m` to the end: no safety counterexample, and `sometimes`
/// reached.
fn safe(m: &HoldModel, sometimes: &'static str) {
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model, liar {:?}, forger {}, {} faults: {} states ({} unique), {:.1?}",
        m.liar,
        m.forge,
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .filter_map(|&name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
    assert!(c.discovery(sometimes).is_some(), "never: {sometimes}");
}

/// Finds a counterexample to `name` in `m`, and prints it.
fn found(m: &HoldModel, name: &'static str, what: &str) {
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c
        .discovery(name)
        .unwrap_or_else(|| panic!("{what}: not found"));
    eprintln!("{name}, {what}:\n{}", trace(m, path));
}

/// Voter 3 signs a grant for whoever asks. Two candidates then hold one
/// epoch under two valid certificates, each with an honest voter and the
/// liar: the certificates hold a proof against the liar alone, and once
/// both holders' effects reach the sink, the sink convicts it.
#[test]
fn an_equivocating_voter_is_convicted() {
    let m = HoldModel {
        liar: Some(3),
        liveness: false,
        ..HoldModel::new(CALM_BY, faults())
    };
    safe(&m, "the sink convicts the liar");
}

/// A process outside the hold sends the sink an effect under an epoch
/// above every grant, with signatures it cannot make: the sink refuses it,
/// and the holder is not fenced out.
#[test]
fn a_forged_certificate_is_refused() {
    let m = HoldModel {
        forge: true,
        liveness: false,
        ..HoldModel::new(CALM_BY, faults())
    };
    safe(&m, "a second tenure");
}

/// A planted bug: the sink's fence takes any signature. The forged
/// certificate gets through.
#[test]
fn a_trusting_fence_is_found() {
    let m = HoldModel {
        forge: true,
        liveness: false,
        mutant: Mutant::TrustingFence,
        ..HoldModel::new(CALM_BY, 0)
    };
    found(
        &m,
        "the sink takes only certified epochs",
        "a fence that trusts every signature",
    );
}

/// A planted bug: the sink checks tokens alone. With an equivocating
/// voter, it takes the effects of two holders of one epoch.
#[test]
fn a_sink_without_certificates_is_found() {
    let m = HoldModel {
        liar: Some(3),
        liveness: false,
        mutant: Mutant::PlainSink,
        ..HoldModel::new(CALM_BY, 2)
    };
    found(
        &m,
        "the sink takes one holder per epoch",
        "a sink that checks no certificate",
    );
}

/// The holder may write once, which raises its state version past the
/// other candidate's, and hand the hold over once, at any moment and to a
/// successor behind it or not. The hold stays safe and live: a successor
/// behind the state never acts on a handover, and the hold moves on.
/// Two faults, also in the nightly run: about 1.5 million states and
/// 2.2 GB. Three faults reach 16 million states, more memory than a
/// runner has.
#[test]
fn handovers_are_safe_and_live() {
    let m = HoldModel {
        handovers: true,
        ..HoldModel::new(CALM_BY, faults().min(2))
    };
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "hold model with handovers, {} faults: {} states ({} unique), {:.1?}",
        m.faults,
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    let failed: Vec<_> = SAFETY
        .iter()
        .copied()
        .chain([
            "each epoch has one holder",
            "epochs grow from tenure to tenure",
            "once calm, some candidate holds",
            "once calm, no holder is superseded unless declared dead",
        ])
        .filter_map(|name| Some((name, c.discovery(name)?)))
        .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    let names: Vec<_> = failed.iter().map(|(name, _)| *name).collect();
    assert!(names.is_empty(), "counterexamples: {names:?}");
}

/// A planted bug: a handover carries no state version. A successor behind
/// the holder's writes takes the hold, and acts on state older than its
/// former holder's until a voter that knows the newer version stops it.
#[test]
fn a_blind_handover_is_found() {
    let m = HoldModel {
        handovers: true,
        mutant: Mutant::BlindHandover,
        ..HoldModel::new(CALM_BY, 0)
    };
    found(
        &m,
        "a successor takes no handover behind its former holder",
        "a handover to a successor behind the state",
    );
}

/// A voter whose disk is lost, during a grant or after it, comes back
/// without its state in a new incarnation, and recovers from the other two
/// before it votes again; they record the recovery, and candidates drop
/// the votes of its lifetime before: no epoch has two holders, the sink
/// takes one holder per epoch, once calm the hold is held, and the voter
/// that recovered votes again.
#[test]
fn a_voter_that_lost_its_state_keeps_every_epoch_to_one_holder() {
    let m = HoldModel {
        amnesia: true,
        ..HoldModel::new(CALM_BY, faults().min(2))
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let failed: Vec<_> = [
        "each epoch has one holder",
        "epochs grow from tenure to tenure",
        "the sink never takes an older token",
        "the sink takes one holder per epoch",
        "once calm, some candidate holds",
    ]
    .into_iter()
    .filter_map(|name| Some((name, c.discovery(name)?)))
    .collect();
    for (name, path) in &failed {
        eprintln!("{name}: counterexample\n{}", trace(&m, path.clone()));
    }
    assert!(
        failed.is_empty(),
        "{:?}",
        failed.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert!(
        c.discovery("a voter that lost its state recovers and votes")
            .is_some(),
        "no voter recovered"
    );
}

/// A planted bug: candidates that count the votes a voter gave before it
/// lost its state, after it recovered. The vote of the earlier lifetime
/// and one of the later complete two quorums for one epoch.
#[test]
fn candidates_that_ignore_recoveries_are_found() {
    let m = HoldModel {
        amnesia: true,
        mutant: Mutant::UnfencedRecovery,
        liveness: false,
        ..HoldModel::new(CALM_BY, faults().clamp(2, 3))
    };
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    let path = c
        .discovery("each epoch has one holder")
        .expect("an epoch held twice is found");
    eprintln!("{}", trace(&m, path));
}

/// A planted bug: a voter that lost its state votes again, from nothing.
/// It grants an epoch it granted before to another candidate, which then
/// holds it too.
#[test]
fn a_voter_that_votes_after_losing_its_state_is_found() {
    let m = HoldModel {
        amnesia: true,
        mutant: Mutant::AmnesicVoter,
        liveness: false,
        ..HoldModel::new(CALM_BY, 2)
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
    eprintln!("{name}, voted after losing its state:\n{}", trace(&m, path));
}
