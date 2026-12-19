//! Model checks of how an attempt for a hold ends, with Stateright, over the
//! real candidate and voter.

use std::time::Instant;

use noxerve_check::Mutant;
use noxerve_check::votes_model::VotesModel;
use stateright::{Checker, HasDiscoveries, Model};

const ENOUGH: &str = "without faults, one attempt is enough";
const HASTY: &str = "no attempt ends while enough voters voted or can";
const GRANTED: &str = "once the faults are over, the candidate gets the hold";
const ENDS: &str = "an attempt without a majority to reach ends";

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// Checks `m` to the end: no counterexample.
fn holds(m: &VotesModel) {
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_bfs().join();
    eprintln!(
        "{m:?}: {} states ({} unique), {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        start.elapsed()
    );
    for name in [ENOUGH, HASTY, GRANTED, ENDS] {
        if let Some(path) = c.discovery(name) {
            panic!("{name}: {:#?}", path.into_actions());
        }
    }
}

/// Finds a counterexample to `name` in `m`.
fn found(m: &VotesModel, name: &'static str) {
    let finish = HasDiscoveries::AnyOf([name].into());
    let checker = m.clone().checker().threads(threads());
    let c = checker.finish_when(finish).spawn_bfs().join();
    let path = c.discovery(name).expect("the planted bug is found");
    eprintln!("{name}: {} steps", path.into_actions().len());
}

/// However slow the voters are, the candidate's first attempt gets the hold.
#[test]
fn slow_voters_grant_the_first_attempt() {
    holds(&VotesModel::new(0, 0, 0));
}

/// A voter stops for good, or an answer is lost, or two voters stop, or the
/// candidate is cut off and reaches the voters again. With
/// `NOXERVE_MODEL_FAULTS` at 2 or more (the nightly run), also two of these
/// in one run.
#[test]
fn an_attempt_ends_with_the_hold_or_without_a_majority() {
    let mut runs = vec![(1, 0, 0, 8), (0, 1, 0, 8), (2, 0, 0, 2), (0, 0, 1, 7)];
    let faults = std::env::var("NOXERVE_MODEL_FAULTS").ok();
    if faults.is_some_and(|f| f.parse::<u8>().expect("NOXERVE_MODEL_FAULTS is a number") >= 2) {
        runs.extend([(1, 1, 0, 8), (0, 1, 1, 7), (1, 0, 1, 7)]);
    }
    for (deaths, losses, cuts, rounds) in runs {
        holds(&VotesModel {
            rounds,
            ..VotesModel::new(deaths, losses, cuts)
        });
    }
}

/// A planted bug: an attempt has a deadline. Slow voters then fail it.
#[test]
fn a_deadline_is_found() {
    let m = VotesModel {
        mutant: Mutant::Deadline,
        ..VotesModel::new(0, 0, 0)
    };
    found(&m, ENOUGH);
}

/// A planted bug: the candidate does not hear that there is no way to a
/// voter. With two of three voters dead, or the candidate cut off, its
/// attempt goes on for ever.
#[test]
fn a_candidate_deaf_to_its_links_is_found() {
    for (deaths, cuts) in [(2, 0), (0, 1)] {
        let m = VotesModel {
            mutant: Mutant::DeafToLinks,
            ..VotesModel::new(deaths, 0, cuts)
        };
        found(&m, ENDS);
    }
}

/// A planted bug: a voter that voted counts as one that cannot, once a
/// later copy of the request finds no way to it.
#[test]
fn a_forgotten_vote_is_found() {
    let m = VotesModel {
        mutant: Mutant::ForgottenVote,
        ..VotesModel::new(2, 0, 0)
    };
    found(&m, HASTY);
}
