//! Model checks of the earlier designs of an object's outcome across stem
//! changes, with Stateright.
//!
//! Each scenario is an execution that a review of an earlier design
//! found, and each test finds it under the design it broke, in the
//! scenario it was written as and, where there is one, in its smallest
//! scenario too. The fifth design's second execution is a replay: its
//! runs need many faults in one order, which a search of 800 million
//! states did not reach, so the test takes them step by step. The current
//! rules are checked in `decree_model`, where every one of these
//! scenarios holds.
//!
//! Every check stops at `NOXERVE_MODEL_STATES` states and fails if it
//! did not finish by then, naming the states it searched. They take
//! minutes and gigabytes, so only the protocol checks run them.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::outcome_model::{Action, Envelope, Faults, Msg, OutcomeModel, Rules, World};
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
    let checker = m
        .clone()
        .checker()
        .threads(threads())
        .target_state_count(cap())
        .finish_when(HasDiscoveries::AnyOf([name].into()));
    found(what, &m, name, start, checker.spawn_dfs().join());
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

/// The second design, with two resolvers at once, one on each side of
/// the completion, and round messages answered into the void or handled
/// twice.
#[test]
#[ignore = "run by the protocol checks"]
fn rival_rounds_break_the_second_design() {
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
    a_record_dropped_for_a_notice_breaks_the_fifth_design: notice under Fifth breaks ONE_SET,
    // Searched with faults first (`faults_first`), which changes only the
    // order of the search, not what it finds; the replay below is the
    // execution itself.
    an_out_set_beside_unreached_receivers_breaks_the_fifth_design: out_and_unreached under Fifth breaks USABLE,
}

/// Takes the first action enabled in `w` that `pick` accepts, and fails
/// naming `what` if there is none.
fn take(
    m: &OutcomeModel,
    w: &World,
    what: &str,
    pick: impl Fn(&Action) -> bool,
    trace: &mut String,
) -> World {
    let mut actions = Vec::new();
    m.actions(w, &mut actions);
    let Some(a) = actions.into_iter().find(|a| pick(a)) else {
        panic!("{what}: not enabled in\n{}\n{trace}", m.describe(w));
    };
    *trace += &format!("  {a:?}\n");
    m.next_state(w, a).expect("a next state")
}

fn deliver(from: u8, to: u8, msg: impl Fn(&Msg) -> bool) -> impl Fn(&Action) -> bool {
    move |a: &Action| matches!(a, Action::Deliver(Envelope { from: f, to: t, msg: x }) if *f == from && *t == to && msg(x))
}

/// The execution of `out_and_unreached`, replayed step by step: each step
/// must be enabled, and once nothing but faults is left, the key is not
/// usable while every first set keeps a write quorum up with its state.
/// A stray first use reaches 1 alone, 3 is declared dead and dropped,
/// 4 and 5 are declared dead before 1's push reaches them and dropped by
/// the change to 2, certified early, and 2 dies once it reported. The
/// completion of the change to 1 counts 3 out and names 4 and 5 as not
/// reached; all three come back. Worker 1 resolves the outcome at 0, and
/// no round knows the decree's value, so 3 stays out and the round hears
/// 1 alone.
#[test]
fn an_out_set_beside_unreached_receivers_replays_against_the_fifth_design() {
    let m = OutcomeModel::out_and_unreached(Rules::Fifth);
    let mut w = m.init_states().remove(0);
    let mut trace = String::new();
    let t = &mut trace;
    let is = |x: Action| move |a: &Action| *a == x;
    w = take(&m, &w, "a first use at 0", is(Action::Start(0)), t);
    w = take(
        &m,
        &w,
        "it reaches 1",
        deliver(10, 1, |x| *x == Msg::First(0, 0)),
        t,
    );
    w = take(&m, &w, "3 declared", is(Action::Declare(3)), t);
    w = take(&m, &w, "the change to 1", is(Action::Certify), t);
    w = take(&m, &w, "3 learns of it", is(Action::Learn(3)), t);
    w = take(
        &m,
        &w,
        "3 refuses the first use",
        deliver(10, 3, |x| *x == Msg::First(0, 0)),
        t,
    );
    w = take(&m, &w, "1 learns and pushes", is(Action::Learn(1)), t);
    w = take(&m, &w, "4 declared", is(Action::Declare(4)), t);
    w = take(&m, &w, "5 declared", is(Action::Declare(5)), t);
    w = take(&m, &w, "2 learns", is(Action::Learn(2)), t);
    w = take(
        &m,
        &w,
        "2 reports and dies",
        |a| matches!(a, Action::Reported(2, then) if **then == Action::Die(2)),
        t,
    );
    w = take(&m, &w, "the change to 2", is(Action::Certify), t);
    w = take(
        &m,
        &w,
        "1 reports, and the change to 1 completes",
        |a| matches!(a, Action::Reported(1, then) if **then == Action::Complete),
        t,
    );
    for r in [3, 4, 5] {
        w = take(
            &m,
            &w,
            "a declared worker comes back",
            is(Action::Return(r)),
            t,
        );
    }
    w = take(&m, &w, "1 hears the completion", is(Action::Hear(1)), t);
    w = take(
        &m,
        &w,
        "1 learns of the change to 2",
        is(Action::Learn(1)),
        t,
    );
    w = take(
        &m,
        &w,
        "1 reports, and the change to 2 completes",
        |a| matches!(a, Action::Reported(1, then) if **then == Action::Complete),
        t,
    );
    w = take(&m, &w, "1 hears that completion", is(Action::Hear(1)), t);
    w = take(
        &m,
        &w,
        "1 resolves the outcome at 0",
        is(Action::Resolve(1)),
        t,
    );
    w = take(
        &m,
        &w,
        "1 promises",
        deliver(1, 1, |x| matches!(x, Msg::Resolve(0, _, false))),
        t,
    );
    w = take(
        &m,
        &w,
        "3 stays out",
        deliver(1, 3, |x| matches!(x, Msg::Resolve(0, _, false))),
        t,
    );
    // Whatever is left to do, in the order the model offers it.
    for _ in 0..10_000 {
        let mut actions = Vec::new();
        m.actions(&w, &mut actions);
        let Some(a) = actions.into_iter().find(|a| !a.is_fault()) else {
            break;
        };
        *t += &format!("  {a:?}\n");
        w = m.next_state(&w, a).expect("a next state");
    }
    let usable = m
        .properties()
        .into_iter()
        .find(|p| p.name == USABLE)
        .expect("the property");
    assert!(
        !(usable.condition)(&m, &w),
        "the key is usable after\n{trace}{}",
        m.describe(&w)
    );
    eprintln!(
        "outcome model, out_and_unreached: replayed, the key is not usable:\n{trace}{}",
        m.describe(&w)
    );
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
