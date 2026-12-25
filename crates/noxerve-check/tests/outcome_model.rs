//! Model checks of an object's outcome across stem changes with
//! Stateright.
//!
//! Every order of every message is explored. Each scenario is an execution
//! that a review of an earlier design found, or the ground of a planted
//! bug: the model finds the execution under the rules it was found in,
//! and every scenario holds under the current rules. Each bug planted in
//! the current rules is found too, and breaks the property its test names.
//!
//! Every check stops at `NOXERVE_MODEL_STATES` states and fails if it
//! did not finish by then, naming the states it searched. They take
//! minutes and gigabytes, so only the protocol checks run them.
//!
//! # What is not searched in full
//!
//! Each cut names what covers it instead.
//!
//! - **The executions as the reviews wrote them** (`shrinking`,
//!   `growth_wide`, `straddle_wide`, `amnesia_wide`) outgrow the cap
//!   under the current rules. Each is found under the design it breaks,
//!   and the plants found in them are found in them still. The current
//!   rules are searched in full on the smallest scenario of each
//!   execution instead (`straddle`, `amnesia`): a first set of two at 0
//!   and two newcomers at 1, where the earlier designs break the same
//!   way. What that gives up: runs that need three members at 0 and two
//!   newcomers at once. A late acceptance by a member of the set at 0
//!   that is not in the set at 1 is one: with a set of two at 0, the
//!   completion gives `void` only where both reported, so the push again
//!   of such an acceptance is a plant found in `straddle_wide`, and the
//!   report's promise, which stops one after the report, a plant found in
//!   `late`: without a fault the resolver tells the outcome as it hears
//!   the acceptance that chose it, so the acceptance must go unheard. The
//!   class `shrinking` stands for, members that count as resolved because
//!   they are old, has no rule left to break under the current rules (no
//!   member is exempt),
//!   and a set that loses a write quorum as the stem shrinks is searched
//!   in full in `pruned` and `lazy_entry`. A set of three at 0 is searched
//!   in full in `stray`, `one_returning` and `unreached_out`, and a set of
//!   four in `four`.
//! - **Faults of round messages** (an answer lost, or a message handled
//!   twice) are searched in full in `rivals` only, one per run, each kind
//!   in a search of its own (`late` has one too, for a plant it is found
//!   with): `rivals` starts two rounds at most, one on each side of the
//!   completion, and holds every run of `straddle` with one round. A
//!   third round on the same epoch, which a refused resolver would start,
//!   and two faults in one run are not searched (`unreached` runs three
//!   rounds, one before the completion and one for each epoch after it);
//!   a resolver that is refused retries above the promise it was shown,
//!   which is plain Paxos. So is a round before the completion beside the
//!   one that a first use held there starts: one runs per scenario.
//!
//!   Each search of `rivals` stays under the cap. A change that grows
//!   one past it comes with a reduction that brings it back under, not
//!   with a larger cap.
//! - **Pushes and first uses** are not lost or handled twice: a link that
//!   opens again sends them again (rule 13), and each is handled the same
//!   way twice.
//! - **Who resolves.** A member of the latest first set resolves, as a
//!   newcomer to it must before it takes a first use. Another worker that
//!   needs the outcome, such as a stray holder outside it, runs the same
//!   round with another sender; the sender decides only whom the outcome
//!   is told to, and the set the round is on is told it either way. In
//!   `one_returning`, members resolve also where rule 8 gives them the
//!   outcome, so that rounds after the completion run there.
//! - **Telling.** The resolver's outcome and a client's `used` notice
//!   reach their receivers in one step, or, for the notice, not at all: a
//!   member told late acts meanwhile as one never told, which every run
//!   where it is outside the resolver's reach covers. A member that knows
//!   another outcome keeps it, and the property that outcomes agree shows
//!   it.
//! - **Markers** are what a worker knows when it pushes. It does not push
//!   again what it learns later: the receiver then holds an undecided
//!   marker and resolves, which every run covers. With two epochs, as in
//!   most scenarios, there are no markers; `pruned`, `lazy_entry` and
//!   `relay` have three, `relay` with first sets of one.
//! - **What rule 13 drops.** A worker that left the first set drops what
//!   was pushed to it, and then derives nothing from it. It keeps an
//!   outcome it was pushed: no scenario brings a worker back into a first
//!   set it left, where alone it would read that outcome again. Its own
//!   record it keeps until it knows the outcome (see the model's
//!   reductions).
//! - **Lifetimes.** A worker that lost its state is not taken in again by
//!   a later change: it would be a newcomer, as `growth` and `relay`
//!   search. Lifetimes that come back with their state do so in
//!   `returning`, `one_returning` and `four`, before or after the
//!   completion that counted them out, in `one_returning_mortal` beside a
//!   member that dies, and in `unreached` and `unreached_out` from a first
//!   set after the first, where a push may not reach them. A lifetime
//!   declared dead waits for a change of its scenario to drop it, which
//!   each of these has. A region that ends because they came back, or by
//!   an audited `void`, is not searched: the region is kept for good, and
//!   the key waits.
//! - **Liveness** is checked only in runs where every first set keeps a
//!   write quorum up with its state, counting a lifetime declared dead
//!   and not back as down; with fewer, the key waits as a register that
//!   lost a majority does. A death that leaves every write quorum is
//!   checked in `growth`, a loss of state that does in `growth_lost`, a
//!   lifetime that stays away in `one_returning`, and one that comes back
//!   while another dies in `one_returning_mortal`; the two newcomers'
//!   faults in one run are not searched. Nor is liveness after a lost
//!   answer: the link that opens again sends the message again (rule 13),
//!   which the model does not send.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::outcome_model::{Action, Faults, OutcomeModel, OutcomeMutant, Rules, World};
use stateright::{Checker, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const ONE_SET: &str = "a key has at most one first set";
const USABLE: &str = "the key stays usable";
const AGREE: &str = "an outcome is one at each epoch";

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
    for name in [ONE_SET, AGREE, USABLE] {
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

/// The fault budget where the two kinds of fault are searched apart,
/// which covers every run only with a budget of one at most.
fn one_fault() -> u8 {
    let faults = faults();
    assert!(
        faults <= 1,
        "with {faults} faults, a run may have both kinds"
    );
    faults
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
    finds_by(what, m, name, false);
}

/// [`finds`], breadth first if `breadth`: a depth-first search can spend
/// its cap deep in the space before it tries a short run.
fn finds_by(what: &str, m: OutcomeModel, name: &'static str, breadth: bool) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let checker = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(cap())
        .finish_when(HasDiscoveries::AnyOf([name].into()));
    if breadth {
        found(what, &m, name, start, checker.spawn_bfs().join());
    } else {
        found(what, &m, name, start, checker.spawn_dfs().join());
    }
}

/// Prints the counterexample to `name` that `c` found, or fails.
fn found(
    what: &str,
    m: &OutcomeModel,
    name: &'static str,
    start: Instant,
    c: impl Checker<OutcomeModel>,
) {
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
        trace(m, path)
    );
}

/// Under the current rules, every scenario keeps one first set and one
/// outcome per epoch, and every scenario but those that lose a write
/// quorum of a first set keeps the key usable. Each is a test of its own,
/// so that one that fails or grows past the cap does not hide the
/// others. Run by the protocol checks.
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
    a_growth_with_a_lost_state_holds: growth_lost,
    a_straddling_resolution_holds: straddle,
    pruned_stems_hold: pruned,
    a_lost_state_holds: amnesia,
    lifetimes_that_return_hold: returning,
    one_lifetime_that_returns_holds: one_returning,
    one_lifetime_that_returns_beside_a_death_holds: one_returning_mortal,
    an_unreached_receiver_holds: unreached,
    an_unreached_resolver_beside_an_out_set_holds: unreached_out,
    a_first_set_of_four_holds: four,
    a_relayed_key_holds: relay,
}

/// Two resolvers at once, one before the completion and one after it,
/// with round messages answered into the void: the current rules keep
/// one first set and the key usable. Run by the protocol checks, with
/// their fault budget. With a budget of one, a run loses an answer or
/// handles a message twice, never both, so the two kinds are searched
/// apart, and together they search every run.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_across_the_completion_hold_with_answers_lost() {
    holds(
        "rivals, answers lost",
        OutcomeModel::rivals(Rules::Current, one_fault(), Faults::Lost),
        &["two rounds straddle the completion"],
    );
}

/// The same, with round messages handled twice.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_across_the_completion_hold_with_messages_twice() {
    holds(
        "rivals, messages twice",
        OutcomeModel::rivals(Rules::Current, one_fault(), Faults::Twice),
        &["two rounds straddle the completion"],
    );
}

/// The second design, with the same two resolvers and faults.
#[test]
#[ignore = "run by the protocol checks"]
fn two_rounds_across_the_completion_break_the_second_design() {
    finds(
        "rivals",
        OutcomeModel::rivals(Rules::Shortcut, faults(), Faults::Both),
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
    a_dropped_record_breaks_the_third_design: growth under Third breaks ONE_SET,
    an_unreached_receiver_breaks_the_fourth_design: unreached under Fourth breaks AGREE,
    a_silent_out_set_breaks_the_fourth_design: one_returning_mortal under Fourth breaks USABLE,
}

/// Lifetimes that come back after the completion counted them out break
/// the third design, which they answer with their records ignored. The
/// third design drops records too, and that breaks `returning` first, in
/// another way: so its drops are left out here, and what is found is
/// the lifetimes that come back.
#[test]
#[ignore = "run by the protocol checks"]
fn a_lifetime_back_breaks_the_third_design() {
    let m = OutcomeModel {
        prunes: false,
        ..OutcomeModel::returning(Rules::Third)
    };
    finds("returning", m, ONE_SET);
}

/// Each bug planted in the current rules is found, by a test of its own,
/// and breaks the property named.
macro_rules! planted_bugs_are_found {
    ($($test:ident: $mutant:ident in $scenario:ident breaks $property:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the protocol checks"]
        fn $test() {
            finds(
                stringify!($mutant),
                OutcomeModel::$scenario(Rules::Current).with(OutcomeMutant::$mutant),
                $property,
            );
        }
    )*};
}

/// The report's promise, breadth first: the run of `late` that breaks it
/// is short, and the scenario's runs go on far longer.
#[test]
#[ignore = "run by the protocol checks"]
fn a_report_that_promises_nothing_is_found() {
    finds_by(
        "DonePromisesNothing",
        OutcomeModel::late(Rules::Current).with(OutcomeMutant::DonePromisesNothing),
        AGREE,
        true,
    );
}

planted_bugs_are_found! {
    a_first_use_after_the_freeze_is_found: FirstUseAfterFreeze in straddle breaks ONE_SET,
    a_carry_that_skips_its_pushes_is_found: SkipPush in growth_wide breaks ONE_SET,
    old_members_exempt_is_found: ExemptOldMembers in shrinking breaks ONE_SET,
    void_despite_a_push_is_found: VoidDespitePush in growth_wide breaks ONE_SET,
    a_round_that_ignores_acceptances_is_found: ResolveIgnoresAccepts in growth_wide breaks ONE_SET,
    a_lost_state_that_answers_is_found: LostStateAnswers in amnesia breaks ONE_SET,
    forgotten_regions_are_found: ForgetRegions in pruned breaks ONE_SET,
    marks_only_where_accepted_are_found: MarkOnlyAtEpoch in relay breaks ONE_SET,
    pushes_before_the_completion_are_found: PushAtOnce in relay breaks ONE_SET,
    a_late_settle_not_pushed_again_is_found: SkipRepush in straddle_wide breaks ONE_SET,
    an_out_set_that_answers_is_found: OutSetAnswers in unreached_out breaks AGREE,
    an_out_set_silent_where_it_must_answer_is_found: NoResidualAnswers in returning breaks USABLE,
    a_dropped_own_record_is_found: DropOwnRecord in growth breaks ONE_SET,
    a_return_that_ignores_its_records_is_found: ReturnIgnoresRecords in returning breaks ONE_SET,
    an_unnamed_receiver_is_found: UnnamedReceivers in unreached breaks AGREE,
    an_unreached_lifetime_that_reports_is_found: UnreachedReports in unreached breaks AGREE,
    a_decree_value_ignored_is_found: DecreeValueIgnored in one_returning breaks AGREE,
    a_loose_boundary_is_found: LooseBoundary in lazy_entry breaks AGREE,
}
