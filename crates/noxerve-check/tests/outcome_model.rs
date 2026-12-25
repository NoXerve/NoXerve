//! Model checks of an object's outcome across stem changes with
//! Stateright.
//!
//! Every order of every message is explored. Each scenario is an execution
//! that a review of an earlier design found: the model finds it under the
//! rules it was found in, and every scenario holds under the current
//! rules. Each bug planted in the current rules is found too.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::outcome_model::{Action, OutcomeModel, OutcomeMutant, Rules, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A scenario's name, and the scenario under some rules.
type Scenario = (&'static str, fn(Rules) -> OutcomeModel);

const ONE_SET: &str = "a key has at most one first set";
const USABLE: &str = "the key stays usable";

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &OutcomeModel, path: Path<World, Action>) -> String {
    let mut out = String::new();
    for (state, action) in path.into_vec() {
        out += &format!("{}\n", m.describe(&state));
        if let Some(a) = action {
            out += &format!("  {a:?}\n");
        }
    }
    out
}

/// Checks `m` in full: no property fails that must always hold, and a
/// first use completes in some run.
fn holds(what: &str, m: OutcomeModel, also: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m.clone().checker().threads(threads()).spawn_dfs().join();
    eprintln!(
        "outcome model, {what}: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    for name in [ONE_SET, USABLE] {
        if let Some(path) = c.discovery(name) {
            panic!("{what}: {name}: counterexample\n{}", trace(&m, path));
        }
    }
    for name in ["a first use completes"]
        .into_iter()
        .chain(also.iter().copied())
    {
        assert!(c.discovery(name).is_some(), "{what}: never: {name}");
    }
}

/// The fault budget of the concurrent rounds: `NOXERVE_MODEL_FAULTS`, 1
/// if unset.
fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(1)
}

/// Finds a counterexample in `m` to the property `name`.
fn finds(what: &str, m: OutcomeModel, name: &'static str) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_bfs()
        .join();
    let path = c
        .discovery(name)
        .unwrap_or_else(|| panic!("{what}: the model finds no counterexample to {name}"));
    eprintln!("{what}:\n{}", trace(&m, path));
}

/// Under the current rules, every scenario keeps one first set, and every
/// scenario but those that lose a write quorum of a first set keeps the
/// key usable.
#[test]
fn every_scenario_holds_under_the_current_rules() {
    let scenarios: [Scenario; 7] = [
        ("shrinking", OutcomeModel::shrinking),
        ("lazy entry", OutcomeModel::lazy_entry),
        ("stray", OutcomeModel::stray),
        ("growth", OutcomeModel::growth),
        ("straddle", OutcomeModel::straddle),
        ("pruned", OutcomeModel::pruned),
        ("amnesia", OutcomeModel::amnesia),
    ];
    for (what, scenario) in scenarios {
        holds(what, scenario(Rules::Current), &[]);
    }
}

/// Two resolvers at once, one before the completion and one after it,
/// with round messages answered into the void and handled twice:
/// the current rules keep one first set and the key usable. Run by the
/// protocol checks, with their fault budget.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_across_the_completion_hold_under_the_current_rules() {
    holds(
        "rivals",
        OutcomeModel::rivals(Rules::Current, faults()),
        &["two rounds straddle the completion"],
    );
}

/// The second design, with the same two resolvers and faults.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_across_the_completion_break_the_second_design() {
    finds(
        "rivals",
        OutcomeModel::rivals(Rules::Shortcut, faults()),
        ONE_SET,
    );
}

/// The first design: a set that shrinks lets old members take a second
/// first use.
#[test]
fn a_shrinking_set_breaks_the_first_design() {
    finds(
        "shrinking",
        OutcomeModel::shrinking(Rules::Exempting),
        ONE_SET,
    );
}

/// The first design: a member that entered a set unresolved counts as
/// resolved at the next epoch.
#[test]
fn a_lazy_entry_breaks_the_first_design() {
    finds(
        "lazy entry",
        OutcomeModel::lazy_entry(Rules::Exempting),
        ONE_SET,
    );
}

/// The first design: a stray met by a freeze leaves the key stuck.
#[test]
fn a_stray_breaks_the_first_design() {
    finds("stray", OutcomeModel::stray(Rules::Exempting), USABLE);
}

/// The second design: a resolution that straddles the completion settles
/// `used` after members took `void`.
#[test]
fn a_straddling_resolution_breaks_the_second_design() {
    finds("straddle", OutcomeModel::straddle(Rules::Shortcut), ONE_SET);
}

/// The second design: pruned stems let newcomers take `void` for a key
/// that the completion left undecided.
#[test]
fn pruned_stems_break_the_second_design() {
    finds("pruned", OutcomeModel::pruned(Rules::Shortcut), ONE_SET);
}

/// The second design: a member that lost its state answers a resolution.
#[test]
fn a_lost_state_answering_breaks_the_second_design() {
    finds("amnesia", OutcomeModel::amnesia(Rules::Shortcut), ONE_SET);
}

/// Each bug planted in the current rules is found.
#[test]
fn every_planted_bug_is_found() {
    let plants = [
        (
            OutcomeMutant::FirstUseAfterFreeze,
            OutcomeModel::growth(Rules::Current),
        ),
        (
            OutcomeMutant::SkipPush,
            OutcomeModel::growth(Rules::Current),
        ),
        (
            OutcomeMutant::ExemptOldMembers,
            OutcomeModel::shrinking(Rules::Current),
        ),
        (
            OutcomeMutant::VoidDespitePush,
            OutcomeModel::growth(Rules::Current),
        ),
        (
            OutcomeMutant::ResolveIgnoresAccepts,
            OutcomeModel::growth(Rules::Current),
        ),
        (
            OutcomeMutant::DonePromisesNothing,
            OutcomeModel::straddle(Rules::Current),
        ),
        (
            OutcomeMutant::LostStateAnswers,
            OutcomeModel::amnesia(Rules::Current),
        ),
        (
            OutcomeMutant::PruneRegions,
            OutcomeModel::pruned(Rules::Current),
        ),
    ];
    for (mutant, m) in plants {
        finds(&format!("{mutant:?}"), m.with(mutant), ONE_SET);
    }
}
