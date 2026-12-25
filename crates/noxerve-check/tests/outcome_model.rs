//! Model checks of an object's outcome across stem changes with
//! Stateright.
//!
//! Every order of every message is explored. Each scenario is an execution
//! that a review of an earlier design found: the model finds it under the
//! rules it was found in, and every scenario holds under the current
//! rules. Each bug planted in the current rules is found too.
//!
//! Every check stops at `NOXERVE_MODEL_STATES` states and fails if it
//! did not finish by then, naming the states it searched. They take
//! minutes and gigabytes, so only the protocol checks run them.
//!
//! # What is not searched in full
//!
//! - **The executions as the reviews wrote them** (`shrinking`,
//!   `growth_wide`, `straddle_wide`, `amnesia_wide`) outgrow the cap
//!   under the current rules. Each is found under the design it breaks,
//!   and the plants first found in them are found in them still. The
//!   current rules are searched in full on the smallest scenario of each
//!   execution instead (`growth`, `straddle`, `amnesia`): a first set of
//!   two at 0 and two newcomers at 1, where the earlier designs break
//!   the same way. What that gives up: runs that need three members at 0
//!   and two newcomers at once. A late acceptance by a member of the set
//!   at 0 that is not in the set at 1 is one; the report's promise, which
//!   stops it, is a plant found in `straddle`. The class `shrinking`
//!   stands for, members that count as resolved because they are old, has
//!   no rule left to break under the current rules (no member is exempt),
//!   and a set that loses a write quorum as the stem shrinks is searched
//!   in full in `pruned` and `lazy_entry`.
//! - **Two concurrent rounds** (`rivals`) start at most two rounds in a
//!   run, one on each side of the completion, with one fault: an answer
//!   lost, or a message handled twice. A third round, which a refused
//!   resolver would start, and two faults in one run are not searched.
//!   One round with every fault order is `straddle`; a resolver that is
//!   refused retries above the promise it was shown, which is plain
//!   Paxos.
//!
//!   `rivals` fills its cap almost to the end (762 million of 800 million
//!   states). A change that grows it past the cap comes with a reduction
//!   that brings it back under, not with a larger cap.
//! - **Faults** touch round messages only. Pushes and first uses are not
//!   lost or handled twice: a link that opens again sends them again
//!   (rule 13), and each is handled the same way twice.
//! - **Liveness** is checked only in runs where every first set keeps a
//!   write quorum up with its state; with fewer, the key waits as a
//!   register that lost a majority does.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::outcome_model::{Action, OutcomeModel, OutcomeMutant, Rules, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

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

/// The most states one check may visit: `NOXERVE_MODEL_STATES`, 5
/// million if unset. A check that reaches it fails, naming its size, so
/// that a scenario that grows is seen and not left to exhaust a runner.
fn cap() -> usize {
    std::env::var("NOXERVE_MODEL_STATES")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_STATES is a number"))
        .unwrap_or(5_000_000)
}

/// Checks `m` in full: no property fails that must always hold, and a
/// first use completes in some run.
fn holds(what: &str, m: OutcomeModel, also: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(cap())
        .spawn_dfs()
        .join();
    eprintln!(
        "outcome model, {what}: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    assert!(
        c.state_count() < cap(),
        "{what}: unfinished at {} states",
        cap()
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

/// Finds a counterexample in `m` to the property `name`, depth first so
/// that memory stays small.
fn finds(what: &str, m: OutcomeModel, name: &'static str) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(cap())
        .finish_when(HasDiscoveries::AnyOf([name].into()))
        .spawn_dfs()
        .join();
    let path = c.discovery(name).unwrap_or_else(|| {
        panic!(
            "{what}: no counterexample to {name} in {} states",
            c.state_count()
        )
    });
    eprintln!(
        "outcome model, {what}: breaks \"{name}\" after {} states, {:.1?}:\n{}",
        c.state_count(),
        start.elapsed(),
        trace(&m, path)
    );
}

/// Under the current rules, every scenario keeps one first set, and every
/// scenario but those that lose a write quorum of a first set keeps the
/// key usable. Each is a test of its own, so that one that fails or grows
/// past the cap does not hide the others. Run by the protocol checks.
macro_rules! holds_under_the_current_rules {
    ($($test:ident: $scenario:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            holds(
                stringify!($scenario),
                OutcomeModel::$scenario(Rules::Current),
                &[],
            );
        }
    )*};
}

// Not searched in full: `shrinking`, `growth_wide`, `straddle_wide` and
// `amnesia_wide`, which outgrow the cap. Their executions are found under
// the designs they break, below; the current rules are searched in full
// on the smaller scenarios of the same executions.
holds_under_the_current_rules! {
    a_lazy_entry_holds: lazy_entry,
    a_stray_holds: stray,
    a_growth_holds: growth,
    a_straddling_resolution_holds: straddle,
    pruned_stems_hold: pruned,
    a_lost_state_holds: amnesia,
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

/// Each execution that a review found breaks the design it was found in,
/// in the scenario it was written as and, where there is one, in its
/// smallest scenario too.
macro_rules! breaks {
    ($($test:ident: $scenario:ident under $rules:ident breaks $property:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            finds(stringify!($scenario), OutcomeModel::$scenario(Rules::$rules), $property);
        }
    )*};
}

breaks! {
    a_shrinking_set_breaks_the_first_design: shrinking under Exempting breaks ONE_SET,
    a_lazy_entry_breaks_the_first_design: lazy_entry under Exempting breaks ONE_SET,
    a_stray_breaks_the_first_design: stray under Exempting breaks USABLE,
    a_straddling_resolution_breaks_the_second_design: straddle_wide under Shortcut breaks ONE_SET,
    a_small_straddling_resolution_breaks_the_second_design: straddle under Shortcut breaks ONE_SET,
    pruned_stems_break_the_second_design: pruned under Shortcut breaks ONE_SET,
    a_lost_state_answering_breaks_the_second_design: amnesia_wide under Shortcut breaks ONE_SET,
    a_small_lost_state_answering_breaks_the_second_design: amnesia under Shortcut breaks ONE_SET,
}

/// Each bug planted in the current rules is found, by a test of its own,
/// and breaks the property named.
macro_rules! planted_bugs_are_found {
    ($($test:ident: $mutant:ident in $scenario:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            finds(
                stringify!($mutant),
                OutcomeModel::$scenario(Rules::Current).with(OutcomeMutant::$mutant),
                ONE_SET,
            );
        }
    )*};
}

planted_bugs_are_found! {
    a_first_use_after_the_freeze_is_found: FirstUseAfterFreeze in growth,
    a_carry_that_skips_its_pushes_is_found: SkipPush in growth_wide,
    old_members_exempt_is_found: ExemptOldMembers in shrinking,
    void_despite_a_push_is_found: VoidDespitePush in growth_wide,
    a_round_that_ignores_acceptances_is_found: ResolveIgnoresAccepts in growth_wide,
    a_report_that_promises_nothing_is_found: DonePromisesNothing in straddle,
    a_lost_state_that_answers_is_found: LostStateAnswers in amnesia,
    pruned_regions_are_found: PruneRegions in pruned,
}
