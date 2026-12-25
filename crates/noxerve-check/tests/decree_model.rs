//! Model checks of an object's decree across stem changes, as Vertical
//! Paxos, with Stateright.
//!
//! Every order of every message is explored. Each scenario is an execution
//! that a review of an earlier design found, which `outcome_model` finds
//! under the design it broke, or the ground of a planted bug. Under these
//! rules every scenario holds, and each planted bug is found and breaks
//! the property its test names.
//!
//! Every check stops at `NOXERVE_MODEL_STATES` states and fails if it did
//! not finish by then, naming the states it searched. They take minutes
//! and gigabytes, so only the protocol checks run them.
//!
//! # What is not searched
//!
//! - **The freeze has no plant.** A worker promises the next first ballot
//!   in the step in which it learns of the change, unless it does not
//!   know the change before complete, and then it can vote for no first
//!   use at its epoch anyway. So in every run the promise stops what the
//!   freeze stops, and a plant that drops the freeze changes no run.
//! - **Faults of round messages** are searched in `rivals` only, one per
//!   run, each kind in a search of its own. Two in one run, and a third
//!   round at one epoch, are not: a refused resolver bids again above the
//!   promise shown, which is plain Paxos.
//! - **Pushes and first uses** are not lost or handled twice: a link that
//!   opens again sends them again (rule 13), and each is handled the same
//!   way twice.
//! - **Liveness** is checked only in runs that lost no answer, and where
//!   every first set keeps a write quorum up with its state, counting a
//!   lifetime declared dead and not back as down. That every certified
//!   change completes is checked in every run.
//! - **Changes** beyond each scenario's chain of at most three epochs, the
//!   audited action and re-seeding. A worker that flaps comes back at most
//!   twice, in `flapping`.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::decree_model::{ALWAYS, Action, DecreeModel, DecreeMutant, Faults, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const SAFE: &str = "every vote is for a value safe at its ballot";
const VFIND: &str = "every first ballot's value is VFindSafe on the decree's read sets";
const SETTLED: &str = "every worker computes settled as the definition gives it";
const COMPLETES: &str = "every certified change completes";
const NULLS: &str = "null changes are at most the comebacks";

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn trace(m: &DecreeModel, path: Path<World, Action>) -> String {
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
/// million if unset. A check that reaches it fails, naming its size.
fn cap() -> usize {
    std::env::var("NOXERVE_MODEL_STATES")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_STATES is a number"))
        .unwrap_or(5_000_000)
}

/// Checks `m` in full: no property fails that must always hold, and a
/// first use completes in some run, with each of `also`.
fn holds(what: &str, m: DecreeModel, also: &[&'static str]) {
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
        "decree model, {what}: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    for name in ALWAYS {
        if let Some(path) = c.discovery(name) {
            panic!("{what}: {name}: counterexample\n{}", trace(&m, path));
        }
    }
    assert!(
        c.state_count() < cap(),
        "{what}: unfinished at {} states",
        cap()
    );
    for name in ["a first use completes"]
        .into_iter()
        .chain(also.iter().copied())
    {
        assert!(c.discovery(name).is_some(), "{what}: never: {name}");
    }
}

/// The fault budget of the concurrent rounds: `NOXERVE_MODEL_FAULTS`, 1
/// if unset, and at most 1, so that a run has one kind of fault.
fn one_fault() -> u8 {
    let faults = std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map(|v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
        .unwrap_or(1);
    assert!(
        faults <= 1,
        "with {faults} faults, a run may have both kinds"
    );
    faults
}

/// Finds a counterexample in `m` to the property `name`, depth first.
fn finds(what: &str, m: DecreeModel, name: &'static str) {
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
        "decree model, {what}: breaks \"{name}\" after {} states, {:.1?}:\n{}",
        c.state_count(),
        start.elapsed(),
        trace(&m, path)
    );
}

/// Every scenario holds. Each is a test of its own, so that one that
/// fails or grows past the cap does not hide the others. Run by the
/// protocol checks.
macro_rules! holds {
    ($($test:ident: $scenario:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            holds(stringify!($scenario), DecreeModel::$scenario(), &[]);
        }
    )*};
}

holds! {
    a_shrinking_set_holds: shrinking,
    a_lazy_entry_holds: lazy_entry,
    a_stray_holds: stray,
    a_growth_holds: growth,
    a_growth_with_a_lost_state_holds: growth_lost,
    a_wide_growth_holds: growth_wide,
    a_round_beside_a_completion_holds: straddle,
    a_wide_round_beside_a_completion_holds: straddle_wide,
    a_late_vote_holds: late,
    pruned_stems_hold: pruned,
    a_lost_state_holds: amnesia,
    a_wide_lost_state_holds: amnesia_wide,
    lifetimes_that_return_hold: returning,
    one_lifetime_that_returns_holds: one_returning,
    one_lifetime_that_returns_beside_a_death_holds: one_returning_mortal,
    an_unreached_receiver_holds: unreached,
    an_unreached_resolver_beside_an_out_set_holds: unreached_out,
    a_first_set_of_four_holds: four,
    a_used_notice_holds: notice,
    an_out_set_beside_unreached_receivers_holds: out_and_unreached,
    a_relayed_key_holds: relay,
    a_flapping_worker_holds: flapping,
    a_change_that_reads_back_holds: reach_back,
    a_push_from_an_out_set_holds: out_push,
}

/// Two resolvers at once with round messages answered into the void.
/// With a budget of one, a run loses an answer or handles a message
/// twice, never both, so the two kinds are searched apart, and together
/// they search every run with one fault.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_hold_with_answers_lost() {
    holds(
        "rivals, answers lost",
        DecreeModel::rivals(one_fault(), Faults::Lost),
        &["two rounds are open at once"],
    );
}

/// The same, with round messages handled twice.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_hold_with_messages_twice() {
    holds(
        "rivals, messages twice",
        DecreeModel::rivals(one_fault(), Faults::Twice),
        &["two rounds are open at once"],
    );
}

/// Each bug planted in the rules is found, and breaks the property named.
macro_rules! plants {
    ($($test:ident: $mutant:ident in $scenario:ident breaks $property:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            finds(
                concat!(stringify!($mutant), " in ", stringify!($scenario)),
                DecreeModel::$scenario().with(DecreeMutant::$mutant),
                $property,
            );
        }
    )*};
}

plants! {
    a_report_without_its_push_is_found: SkipPush in growth breaks VFIND,
    a_report_without_its_promise_is_found: NoPromise in growth breaks SAFE,
    an_unreached_receiver_that_computes_is_found: UnreachedComputes in unreached breaks VFIND,
    a_reply_from_outside_the_read_sets_is_found: OtherReadSet in out_push breaks VFIND,
    a_report_of_the_epoch_before_alone_is_found: RegionNotRead in reach_back breaks SAFE,
    a_round_that_stops_where_nothing_is_settled_is_found: StopsAtUnsettled in returning breaks SAFE,
    an_answer_before_the_decree_is_found: AnswersBeforeDecree in one_returning breaks SAFE,
    a_lost_state_that_answers_is_found: LostStateAnswers in amnesia breaks SAFE,
    a_decision_left_unsaid_is_found: DecisionUnsaid in notice breaks SAFE,
    settling_without_reached_receivers_is_found: SettledIgnoresUnreached in reach_back breaks SAFE,
    settling_without_the_region_is_found: SettledIgnoresRegion in reach_back breaks SAFE,
    settling_computed_without_the_region_is_found: CachedSettlingSkipsRegion in reach_back breaks SETTLED,
    a_null_change_without_a_comeback_is_found: NullWithoutComeback in flapping breaks NULLS,
    a_completion_that_waits_for_the_dead_is_found: WaitsForTheDead in lazy_entry breaks COMPLETES,
}
