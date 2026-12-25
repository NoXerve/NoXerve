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
//! The worlds that gate are small: each scenario's doc says what it
//! covers and why a larger world adds nothing to that. The larger worlds,
//! `*_deep`, as the reviews wrote them, run in a deep check that searches
//! each only as far as the cap, 800 million states in the protocol
//! checks, at depths of about 40 to 70 steps. That search fails on any
//! counterexample, but it proves nothing about the states past the cap,
//! so it gates nothing.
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
//!   twice, in `flapping`, and at most one null change fits in three
//!   epochs: that each has its ground is checked, and the bound of one
//!   null change per comeback that follows is argued, not searched.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::decree_model::{
    ALWAYS, Action, Ballot, DecreeModel, DecreeMutant, Envelope, Faults, Msg, World,
};
use stateright::{Checker, Expectation, HasDiscoveries, Model, Path};

/// One exhaustive check at a time: each can take gigabytes.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const SAFE: &str = "every vote is for a value safe at its ballot";
const VFIND: &str = "every first ballot's value is VFindSafe on the decree's read sets";
const SETTLED: &str = "every worker computes settled as the definition gives it";
const COMPLETES: &str = "every certified change completes";
const NULLS: &str = "every null change follows a comeback since the decree before";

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

/// Searches `m` as far as the cap, and fails only on a counterexample:
/// a bounded search of a world too large to finish, which proves nothing
/// about the states past the cap. Run by the deep protocol check.
fn bounded(what: &str, m: DecreeModel) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let c = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(cap())
        .spawn_dfs()
        .join();
    let reach = if c.state_count() < cap() {
        "finished"
    } else {
        "bounded"
    };
    eprintln!(
        "decree model deep, {what}: {reach} at {} states ({} unique), depth {}, {:.1?}",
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
    assert!(
        ALWAYS.contains(&name),
        "{what}: no property is named {name}"
    );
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
    a_stray_beside_a_second_use_holds: stray_both,
    a_growth_holds: growth,
    a_growth_beside_a_second_use_holds: growth_both,
    a_growth_with_a_lost_state_holds: growth_lost,
    a_wide_growth_holds: growth_wide,
    a_round_beside_a_completion_holds: straddle,
    a_round_beside_a_completion_and_a_second_use_holds: straddle_both,
    a_wide_round_beside_a_completion_holds: straddle_wide,
    a_late_vote_holds: late,
    pruned_stems_hold: pruned,
    a_lost_state_holds: amnesia,
    a_lost_state_beside_a_second_use_holds: amnesia_both,
    a_wide_lost_state_holds: amnesia_wide,
    lifetimes_that_return_hold: returning,
    lifetimes_that_return_beside_a_second_use_hold: returning_both,
    one_lifetime_that_returns_holds: one_returning,
    one_lifetime_that_returns_beside_a_death_holds: one_returning_mortal,
    an_unreached_receiver_holds: unreached,
    a_first_set_of_four_holds: four,
    a_used_notice_holds: notice,
    a_relayed_key_holds: relay,
    a_flapping_worker_holds: flapping,
    a_change_that_reads_back_holds: reach_back,
    a_push_from_an_out_set_holds: out_push,
    an_eager_round_beside_a_growth_holds: eager_growth,
}

/// The larger worlds, each searched as far as the cap and failing only on
/// a counterexample. Run by the deep protocol check, which gates nothing:
/// a bounded search proves nothing about the states past the cap.
macro_rules! deep {
    ($($test:ident: $scenario:ident),* $(,)?) => {$(
        #[test]
        #[ignore = "run by the deep protocol check"]
        fn $test() {
            bounded(stringify!($scenario), DecreeModel::$scenario());
        }
    )*};
}

deep! {
    a_shrinking_set_is_bounded: shrinking_deep,
    a_lazy_entry_is_bounded: lazy_entry_deep,
    a_stray_is_bounded: stray_deep,
    a_growth_is_bounded: growth_deep,
    a_growth_with_a_lost_state_is_bounded: growth_lost_deep,
    a_wide_growth_is_bounded: growth_wide_deep,
    a_round_beside_a_completion_is_bounded: straddle_deep,
    a_wide_round_beside_a_completion_is_bounded: straddle_wide_deep,
    a_late_vote_is_bounded: late_deep,
    pruned_stems_are_bounded: pruned_deep,
    a_lost_state_is_bounded: amnesia_deep,
    a_wide_lost_state_is_bounded: amnesia_wide_deep,
    lifetimes_that_return_are_bounded: returning_deep,
    one_lifetime_that_returns_is_bounded: one_returning_deep,
    one_lifetime_that_returns_beside_a_death_is_bounded: one_returning_mortal_deep,
    an_unreached_resolver_beside_an_out_set_is_bounded: unreached_out_deep,
    a_first_set_of_four_is_bounded: four_deep,
    a_used_notice_is_bounded: notice_deep,
    an_out_set_beside_unreached_receivers_is_bounded: out_and_unreached,
    a_flapping_worker_is_bounded: flapping_deep,
    a_push_from_an_out_set_is_bounded: out_push_deep,
}

/// The rivals' larger world, with answers lost.
#[test]
#[ignore = "run by the deep protocol check"]
fn two_rounds_with_answers_lost_are_bounded() {
    bounded(
        "rivals_deep, answers lost",
        DecreeModel::rivals_deep(one_fault(), Faults::Lost),
    );
}

/// The rivals' larger world, with messages handled twice.
#[test]
#[ignore = "run by the deep protocol check"]
fn two_rounds_with_messages_twice_are_bounded() {
    bounded(
        "rivals_deep, messages twice",
        DecreeModel::rivals_deep(one_fault(), Faults::Twice),
    );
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
    an_answer_before_the_decree_is_found: AnswersBeforeDecree in eager_growth breaks SAFE,
    a_lost_state_that_answers_is_found: LostStateAnswers in amnesia breaks SAFE,
    a_decision_left_unsaid_is_found: DecisionUnsaid in notice breaks SAFE,
    settling_without_reached_receivers_is_found: SettledIgnoresUnreached in reach_back breaks SAFE,
    settling_without_the_region_is_found: SettledIgnoresRegion in reach_back breaks SAFE,
    settling_computed_without_the_region_is_found: CachedSettlingSkipsRegion in reach_back breaks SETTLED,
    a_null_change_without_a_comeback_is_found: NullWithoutComeback in flapping breaks NULLS,
    a_completion_that_waits_for_the_dead_is_found: WaitsForTheDead in lazy_entry breaks COMPLETES,
}

/// A replay: one execution, step by step, with every property that must
/// always hold checked at every state on the way.
struct Replay {
    m: DecreeModel,
    w: World,
    trace: String,
}

impl Replay {
    fn new(m: DecreeModel) -> Self {
        let w = m.init_states().remove(0);
        Self {
            m,
            w,
            trace: String::new(),
        }
    }

    fn check(&self) {
        for p in self.m.properties() {
            if p.expectation == Expectation::Always && !(p.condition)(&self.m, &self.w) {
                panic!(
                    "{}: broken after\n{}{}",
                    p.name,
                    self.trace,
                    self.m.describe(&self.w)
                );
            }
        }
    }

    /// Takes the first action enabled now that `pick` accepts, and fails
    /// naming `what` if there is none.
    fn take(&mut self, what: &str, pick: impl Fn(&Action) -> bool) {
        let mut actions = Vec::new();
        self.m.actions(&self.w, &mut actions);
        let Some(a) = actions.into_iter().find(|a| pick(a)) else {
            panic!(
                "{what}: not enabled in\n{}\n{}",
                self.m.describe(&self.w),
                self.trace
            );
        };
        self.trace += &format!("  {a:?}\n");
        self.w = self.m.next_state(&self.w, a).expect("a next state");
        self.check();
    }

    fn is(&mut self, what: &str, x: Action) {
        self.take(what, move |a| *a == x);
    }

    /// Takes what is left to do, faults aside, in the order the model
    /// offers it, until nothing is.
    fn finish(&mut self) {
        for _ in 0..10_000 {
            let mut actions = Vec::new();
            self.m.actions(&self.w, &mut actions);
            let Some(a) = actions.into_iter().find(|a| !a.is_fault()) else {
                return;
            };
            self.trace += &format!("  {a:?}\n");
            self.w = self.m.next_state(&self.w, a).expect("a next state");
            self.check();
        }
        panic!("no end after 10,000 steps\n{}", self.trace);
    }
}

fn delivers(from: u8, to: u8, msg: impl Fn(&Msg) -> bool) -> impl Fn(&Action) -> bool {
    move |a: &Action| matches!(a, Action::Deliver(Envelope { from: f, to: t, msg: x }) if *f == from && *t == to && msg(x))
}

/// The execution that breaks the fifth design in `out_and_unreached`
/// (`outcome_model`), replayed under these rules. A stray first use
/// reaches 1 alone; 3 is declared dead and dropped, 4 and 5 are declared
/// dead before 1's push reaches them, and 2 dies once it reported. The
/// change to 2, certified early, drops 2, 4 and 5, so the decree of the
/// change to 1 counts 3 out and names 4 and 5 as not reached, and the
/// first ballot of 1 is not settled. All three come back. With no round
/// allowed, the change to 2 alone settles the key: it reads S_0 through 1
/// and 3 and S_1 through 4 and 5, finds the stray, and 1 and 3 vote for
/// it at the first ballot of 2, which is settled.
#[test]
fn an_out_set_beside_unreached_receivers_replays_and_ends_usable() {
    let m = DecreeModel {
        rounds: 0,
        ..DecreeModel::out_and_unreached()
    };
    let s0 = m.place(0);
    let mut r = Replay::new(m);
    r.take("it reaches 1", delivers(10, 1, |x| *x == Msg::First(0, 0)));
    r.is("3 declared", Action::Declare(3));
    r.is("the change to 1", Action::Certify);
    r.is("3 learns of it", Action::Learn(3));
    r.take(
        "3 answers with its epoch",
        delivers(10, 3, |x| *x == Msg::First(0, 0)),
    );
    r.is("1 learns and pushes", Action::Learn(1));
    r.take(
        "the push reaches 2",
        delivers(1, 2, |x| matches!(x, Msg::Push(1, _))),
    );
    r.is("4 declared", Action::Declare(4));
    r.is("5 declared", Action::Declare(5));
    r.is("2 learns", Action::Learn(2));
    r.is("2 reports", Action::Report(2));
    r.is("2 dies", Action::Die(2));
    r.is("the change to 2", Action::Certify);
    r.is("1 reports", Action::Report(1));
    r.is("the change to 1 completes", Action::Complete);
    let (reported, unreached) = DecreeModel::decree(&r.w, 1);
    assert_eq!((reported, unreached), (0b110, 0b11_0000), "{}", r.trace);
    assert_eq!(r.m.settled_first_ballots(&r.w), 0b1, "{}", r.trace);
    for back in [3, 4, 5] {
        r.is("a declared worker comes back", Action::Return(back));
    }
    r.finish();
    let (reported, _) = DecreeModel::decree(&r.w, 2);
    assert_eq!(reported & 0b11_1110, 0b11_1010, "{}", r.trace);
    assert_eq!(r.m.settled_first_ballots(&r.w), 0b101, "{}", r.trace);
    assert_eq!(
        DecreeModel::voters(&r.w, Ballot::first(2), s0),
        0b1010,
        "{}",
        r.trace
    );
    assert!(DecreeModel::ended(&r.w), "{}", r.trace);
    assert_eq!(r.m.first_sets(&r.w), vec![s0], "{}", r.trace);
    eprintln!(
        "decree model, out_and_unreached: replayed, the key is usable:\n{}",
        r.trace
    );
}

/// The execution that breaks the fifth design in `unreached`
/// (`outcome_model`), replayed under these rules. A first use at 0
/// completes on 1, whose `used` notice lets it drop its vote; a first use
/// at 1 then reaches 4. Under the fifth design 1 had nothing to push, and
/// 4 took a second first use. Here 1 pushes the decision itself, and 4
/// votes for it. The fifth design's round before the completion has no
/// step here: a round starts only once its epoch's change is complete.
#[test]
fn a_used_notice_beside_a_change_replays_with_one_first_set() {
    let m = DecreeModel::unreached();
    let s0 = m.place(0);
    let mut r = Replay::new(m);
    r.take("it reaches 1", delivers(10, 1, |x| *x == Msg::First(0, 0)));
    r.take(
        "its notice reaches 1",
        delivers(10, 1, |x| *x == Msg::Know(s0)),
    );
    r.is("the change to 1", Action::Certify);
    r.take("it reaches 4", delivers(11, 4, |x| *x == Msg::First(1, 1)));
    r.is("1 learns and pushes", Action::Learn(1));
    r.take(
        "the push reaches 4",
        delivers(1, 4, |x| matches!(x, Msg::Push(1, _))),
    );
    r.is("1 reports", Action::Report(1));
    r.is("the change to 1 completes", Action::Complete);
    r.is("4 learns of it", Action::Hear(4));
    r.finish();
    assert!(DecreeModel::ended(&r.w), "{}", r.trace);
    assert_eq!(r.m.first_sets(&r.w), vec![s0], "{}", r.trace);
    eprintln!(
        "decree model, unreached: replayed, one first set:\n{}",
        r.trace
    );
}
