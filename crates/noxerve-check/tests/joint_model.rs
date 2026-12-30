//! Model checks of joint actions across keyed objects (docs/as-of.md,
//! sections 6 and 10) with Stateright, over the joint-action machine of
//! each object's holder.
//!
//! Every order of every frame is explored in small configurations, each
//! but the two transfers that share two objects with a search for a run
//! that ends, or loops under fair links, with an action not ended:
//!
//! - the triangle of payments, without faults and with each fault once (a
//!   link that closes, a frame that arrives twice, a handover);
//! - two payments each way between two objects, without faults and with
//!   each fault once;
//! - a transfer over three objects that a leg's own method refuses, and one
//!   that commits across a handover and an answer dropped for room;
//! - two transfers over three objects that share two, and two payments
//!   into an object that pays a third;
//! - a transfer beside ordinary calls, and a consequence sent across a
//!   handover, a closed link and a frame twice;
//! - tickets taken by workers that hear of each other's actions, without
//!   faults and across a handover;
//! - two transfers that share two of three objects, without faults and
//!   with each fault once, across a handover with no lasso search;
//! - with room by age for answers, the payments each way and the
//!   triangle with one limited account, without faults and with a closed
//!   link; the payments into one object, without faults and with each
//!   fault once; the payments into one object with two limited accounts;
//!   a refusal for room in an action over three objects, with an answer
//!   dropped; one of an account while another account's leg waits; the
//!   origin's room kept until every answer; and freed room given to the
//!   oldest waiting leg.
//!
//! With `NOXERVE_MODEL_FAULTS` at 1 or more (the nightly run), larger
//! budgets run too: the triangle with two faults at once; the payments each
//! way with every fault and two handovers; the transfer over three objects
//! and the tickets with every fault; the payments into one object with a
//! handover; a refusal for room over four objects with a closed link;
//! and, by random walks, the two refusals for room over four objects
//! across a handover, the triangle with every fault and two
//! handovers and the two transfers that share two objects with every
//! fault.
//!
//! Each planted bug of crates/noxerve-check/plants_joint.py names the
//! property it must break, in `NOXERVE_JOINT_EXPECT`. Then a check fails
//! only if that property fails, and passes, so that the bug is not found,
//! if only others do.

use std::sync::Mutex;
use std::time::Instant;

use noxerve_check::joint_model::JointModel;
use noxerve_check::joint_model::plan::Plan;
use stateright::{Checker, HasDiscoveries, Model, UniformChooser};

/// One exhaustive check at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

fn faults() -> u8 {
    std::env::var("NOXERVE_MODEL_FAULTS")
        .ok()
        .map_or(0, |v| v.parse().expect("NOXERVE_MODEL_FAULTS is a number"))
}

fn states() -> usize {
    std::env::var("NOXERVE_MODEL_STATES")
        .ok()
        .map_or(5_000_000, |v| {
            v.parse().expect("NOXERVE_MODEL_STATES is a number")
        })
}

/// The property a planted bug must break, if a plant is checked.
fn expected() -> Option<String> {
    std::env::var("NOXERVE_JOINT_EXPECT").ok()
}

/// Prints every property that `c` found false, with its counterexample,
/// and returns their names.
fn failures(name: &str, m: &JointModel, c: &impl Checker<JointModel>) -> Vec<&'static str> {
    let properties = m.properties();
    let mut failed = Vec::new();
    for (property, path) in c.discoveries() {
        let failure =
            (properties.iter()).any(|p| p.name == property && p.expectation.discovery_is_failure());
        if failure {
            eprintln!("{name}: {property}, at {:#?}", path.last_state());
            eprintln!("{name}: {property}, by {:#?}", path.into_actions());
            failed.push(property);
        }
    }
    failed
}

/// Checks `plan` to the end: no property fails, and each of `examples` is
/// met in some state. With a planted bug, it searches until the property
/// the bug must break fails, and fails only then.
fn holds(name: &str, plan: Plan, examples: &[&'static str]) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let m = JointModel::new(plan);
    let expect = expected().map(|want| {
        let mut names = m.properties().into_iter().map(|p| p.name);
        let property = names.find(|&p| p == want);
        (want, property)
    });
    let finish = match &expect {
        None => HasDiscoveries::AnyFailures,
        Some((_, Some(property))) => HasDiscoveries::AnyOf([*property].into()),
        Some((want, None)) => {
            eprintln!("{name}: no property is named {want}, so no plant can break it");
            return;
        }
    };
    let start = Instant::now();
    let checker = m.clone().checker().threads(threads());
    let c = checker.finish_when(finish).spawn_bfs().join();
    eprintln!(
        "{name}: {} states ({} unique), depth {}, {:.1?}",
        c.state_count(),
        c.unique_state_count(),
        c.max_depth(),
        start.elapsed()
    );
    let failed = failures(name, &m, &c);
    if let Some((_, Some(property))) = expect {
        assert!(
            !failed.contains(&property),
            "{name}: {property} fails, as the planted bug must make it"
        );
        eprintln!("{name}: {property} holds, so the planted bug is not found");
        return;
    }
    assert!(failed.is_empty(), "{name}: {failed:?}");
    for example in examples {
        assert!(
            c.discovery(example).is_some(),
            "{name}: no example of {example}"
        );
    }
}

/// `plan`, also searched for a run that ends, or loops under fair links,
/// with an action not ended.
fn lasso(plan: Plan) -> Plan {
    Plan {
        lasso: true,
        ..plan
    }
}

/// The triangle of payments without faults: every transfer commits, the
/// oldest first, and the others go again with their tickets.
#[test]
fn the_triangle_of_payments_commits_every_transfer() {
    let examples = ["a_retry_commits", "a_leg_waits_for_a_younger_action"];
    holds("triangle", lasso(Plan::triangle()), &examples);
}

/// The triangle with a handover of any object at any moment: the new
/// holder loads the pledge, the answers and the attempts saved, and the
/// others send it what it lacks.
#[test]
fn a_handover_moves_the_pledges_and_answers_in_one_step() {
    holds(
        "triangle, a handover",
        lasso(Plan::triangle().faults(0, 0, 1)),
        &["a_pledge_moved_by_a_handover_is_applied"],
    );
}

/// The triangle with a frame that arrives twice: a leg's answer is saved,
/// and a copy of the leg gets it again and applies nothing.
#[test]
fn a_leg_that_arrives_twice_takes_effect_once() {
    holds(
        "triangle, a frame twice",
        lasso(Plan::triangle().faults(0, 1, 0)),
        &["every_action_ends_after_a_frame_twice"],
    );
}

/// The triangle with a link that closes: what was in flight on it is lost,
/// and both ends send again what the other may lack.
#[test]
fn a_link_that_closes_loses_nothing_saved() {
    holds(
        "triangle, a link closes",
        lasso(Plan::triangle().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// Two payments each way, begun at once: the younger waits at one object
/// and is refused at the other, and goes again.
#[test]
fn payments_each_way_both_commit() {
    holds(
        "payments each way",
        lasso(Plan::swap()),
        &["a_retry_commits"],
    );
}

/// Two payments each way with a link that closes.
#[test]
fn payments_each_way_across_a_closed_link() {
    holds(
        "payments each way, a link closes",
        lasso(Plan::swap().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// Two payments each way with a frame that arrives twice.
#[test]
fn payments_each_way_with_a_frame_twice() {
    holds(
        "payments each way, a frame twice",
        lasso(Plan::swap().faults(0, 1, 0)),
        &["every_action_ends_after_a_frame_twice"],
    );
}

/// Two payments each way with a handover.
#[test]
fn payments_each_way_across_a_handover() {
    holds(
        "payments each way, a handover",
        lasso(Plan::swap().faults(0, 0, 1)),
        &["a_pledge_moved_by_a_handover_is_applied"],
    );
}

/// A transfer over three objects that one leg's own method refuses aborts
/// at every participant.
#[test]
fn a_refused_leg_aborts_every_participant() {
    holds(
        "three objects, refused",
        lasso(Plan::three_way(0)),
        &["an_action_fails_by_its_methods_refusal"],
    );
}

/// A transfer over three objects across a handover, and an answer dropped
/// for room: a participant that lacks an answer gets it from one that holds
/// it.
#[test]
fn answers_reach_a_participant_that_lacks_them() {
    holds(
        "three objects, a handover",
        lasso(Plan::three_way(1).faults(0, 0, 1)),
        &[
            "every_action_ends_after_an_answer_is_dropped",
            "a_pledge_moved_by_a_handover_is_applied",
        ],
    );
}

/// Two transfers over three objects that share two: the younger goes again
/// only once every pledge that refused it ended, and its retry releases a
/// pledge of its earlier attempt. With no lasso search, which takes most of
/// a runner's memory here.
#[test]
fn transfers_that_share_two_objects_both_commit() {
    holds(
        "two transfers sharing two objects",
        Plan::overlap(),
        &[
            "a_retry_commits",
            "a_retry_meets_a_pledge_of_its_earlier_attempt",
        ],
    );
}

/// Two payments into an object that pays a third: the oldest leg waiting
/// is served first.
#[test]
fn payments_into_one_object_are_served_oldest_first() {
    holds(
        "payments into one object",
        lasso(Plan::hub()),
        &["two_legs_wait_behind_one_pledge"],
    );
}

/// A transfer beside ordinary calls: a leg waits for a lull, and a call for
/// the pledge's outcome.
#[test]
fn calls_and_legs_wait_for_each_other() {
    holds(
        "beside calls",
        lasso(Plan::beside_calls()),
        &["a_leg_waits_for_a_save"],
    );
}

/// A consequence is sent until it is acknowledged, across a handover, a
/// closed link and a frame twice, and runs once.
#[test]
fn a_consequence_is_sent_until_acknowledged_and_runs_once() {
    holds(
        "a consequence",
        lasso(Plan::consequence().faults(1, 1, 1)),
        &["a_consequence_is_taken_after_a_handover"],
    );
}

/// A worker that heard of an action, from a frame of any object its legs
/// reached, begins only younger ones.
#[test]
fn tickets_spread_on_joint_frames() {
    holds(
        "tickets spread",
        lasso(Plan::spread()),
        &["a_worker_takes_a_ticket_above_its_own_count"],
    );
}

/// A new holder's worker begins its actions above every ticket saved with
/// the object it loads.
#[test]
fn tickets_spread_across_a_handover() {
    holds(
        "tickets spread, a handover",
        lasso(Plan::spread().faults(0, 0, 1)),
        &[],
    );
}

/// Two transfers that share two of three objects: a retry meets a pledge
/// of its earlier attempt, and waits for every answer and notice.
#[test]
fn transfers_over_three_objects_that_share_two_both_commit() {
    holds(
        "two transfers over three objects",
        lasso(Plan::overlap_three()),
        &["a_retry_commits", "every_action_commits"],
    );
}

/// The two transfers over three objects with a link that closes.
#[test]
fn transfers_over_three_objects_across_a_closed_link() {
    holds(
        "two transfers over three objects, a link closes",
        lasso(Plan::overlap_three().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// The two transfers over three objects with a frame twice.
#[test]
fn transfers_over_three_objects_with_a_frame_twice() {
    holds(
        "two transfers over three objects, a frame twice",
        lasso(Plan::overlap_three().faults(0, 1, 0)),
        &["every_action_ends_after_a_frame_twice"],
    );
}

/// The two transfers over three objects across a handover. With no lasso
/// search, which passed a runner's memory here.
#[test]
fn transfers_over_three_objects_across_a_handover() {
    holds(
        "two transfers over three objects, a handover",
        Plan::overlap_three().faults(0, 0, 1),
        &[],
    );
}

/// The payments each way, of one account with room for one answer at
/// each object. The older waits at the younger's origin for its room, the
/// younger is refused, and both commit.
#[test]
fn room_never_reorders_the_payments_each_way() {
    holds(
        "payments each way, room for one",
        lasso(Plan::swap_room()),
        &["every_action_commits", "a_leg_waits_for_room"],
    );
}

/// The payments each way with room for one and a link that closes.
#[test]
fn room_for_the_payments_each_way_across_a_closed_link() {
    holds(
        "payments each way, room for one, a link closes",
        lasso(Plan::swap_room().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// The triangle with two payments of one account and room for one answer
/// at each object.
#[test]
fn room_never_reorders_the_triangle() {
    holds(
        "triangle, room for one",
        lasso(Plan::triangle_room()),
        &["every_action_commits"],
    );
}

/// The triangle with room for one and a link that closes.
#[test]
fn room_for_the_triangle_across_a_closed_link() {
    holds(
        "triangle, room for one, a link closes",
        lasso(Plan::triangle_room().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// The payments into one object, two of one account with room for one
/// answer at each object: the younger leg is refused for room while the
/// older holds it, and waits for it while the younger holds it.
#[test]
fn refusals_for_room_keep_the_order_of_age() {
    holds(
        "payments into one object, room for one",
        lasso(Plan::hub_room()),
        &[
            "a_leg_is_refused_for_room",
            "a_leg_waits_for_room",
            "every_action_commits",
        ],
    );
}

/// The payments into one object with room for one and a frame twice: a
/// copy of a leg refused for room gets its saved refusal.
#[test]
fn a_copy_of_a_leg_refused_for_room_is_refused_again() {
    holds(
        "payments into one object, room for one, a frame twice",
        lasso(Plan::hub_room().faults(0, 1, 0)),
        &["every_action_ends_after_a_frame_twice"],
    );
}

/// The payments into one object with room for one and a link that
/// closes: a `joint-room` lost with it is sent again when it opens.
#[test]
fn a_joint_room_lost_with_a_link_is_sent_again() {
    holds(
        "payments into one object, room for one, a link closes",
        lasso(Plan::hub_room().faults(1, 0, 0)),
        &["every_action_ends_after_a_link_closes"],
    );
}

/// The payments into one object with room for one across a handover: the
/// new holder loads its refusals for room, and owes their `joint-room`.
#[test]
fn refusals_for_room_are_kept_across_a_handover() {
    holds(
        "payments into one object, room for one, a handover",
        lasso(Plan::hub_room().faults(0, 0, 1)),
        &[],
    );
}

/// The payments into one object with two limited accounts: a leg waits
/// for its own account's room, beside another account's.
#[test]
fn two_accounts_keep_their_own_room() {
    holds(
        "two accounts",
        lasso(Plan::two_accounts()),
        &["a_leg_waits_for_room", "every_action_commits"],
    );
}

/// The origin keeps its room until it holds every answer, so a leg that
/// reaches it after its attempt aborted waits for that room.
#[test]
fn the_origin_keeps_its_room_until_every_answer() {
    holds(
        "the origin's room",
        lasso(Plan::origin_room()),
        &["a_leg_waits_for_room"],
    );
}

/// Freed room goes to the oldest leg that waits for it, before a retry
/// that is ready in the same step.
#[test]
fn freed_room_goes_to_the_oldest_waiting_leg() {
    holds(
        "the oldest first",
        lasso(Plan::oldest_first()),
        &["a_leg_waits_for_room", "every_action_commits"],
    );
}

/// A refusal for room in an action over three objects, with an answer
/// dropped for room: the participant that dropped it gets it again from
/// the saved refusal.
#[test]
fn a_refusal_for_room_reaches_every_participant() {
    holds(
        "three objects, room for one",
        lasso(Plan::three_room()),
        &["a_leg_is_refused_for_room"],
    );
}

/// A refusal for room of one account while another account's leg waits.
#[test]
fn a_refusal_for_room_names_its_account() {
    holds(
        "two accounts over three objects",
        lasso(Plan::two_accounts_three_ways()),
        &["a_leg_is_refused_for_room"],
    );
}

/// Whether the nightly run's budget is on.
fn nightly() -> bool {
    faults() > 0
}

/// The nightly run: the triangle with a link that closes and a frame twice.
#[test]
fn nightly_triangle_with_a_closed_link_and_a_frame_twice() {
    if nightly() {
        holds(
            "triangle, a link closes, a frame twice",
            Plan::triangle().faults(1, 1, 0),
            &[],
        );
    }
}

/// The nightly run: the triangle with a frame twice and a handover.
#[test]
fn nightly_triangle_with_a_frame_twice_and_a_handover() {
    if nightly() {
        holds(
            "triangle, a frame twice, a handover",
            Plan::triangle().faults(0, 1, 1),
            &[],
        );
    }
}

/// Random walks through `plan`, `NOXERVE_MODEL_STATES` states, for a
/// configuration whose every order is more than a runner holds.
fn walks(name: &str, plan: Plan) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let m = JointModel::new(plan);
    let start = Instant::now();
    let c = (m.clone().checker().threads(threads()))
        .target_state_count(states())
        .target_max_depth(200)
        .finish_when(HasDiscoveries::AnyFailures)
        .spawn_simulation(7, UniformChooser)
        .join();
    eprintln!(
        "{name}: {} states, {:.1?}",
        c.state_count(),
        start.elapsed()
    );
    let failed = failures(name, &m, &c);
    assert!(failed.is_empty(), "{name}: {failed:?}");
}

/// The nightly run: random walks through the triangle with every fault at
/// once and two handovers, of one object or of two. With a link that closes
/// and one handover alone, its every order passed 15 GB.
#[test]
fn nightly_triangle_with_every_fault_by_random_walks() {
    if nightly() {
        walks(
            "triangle, every fault, two handovers, random walks",
            Plan::triangle().faults(1, 1, 2),
        );
    }
}

/// The nightly run: random walks through the two transfers that share two
/// objects, with every fault. With a handover alone, its every order passed
/// 15 GB.
#[test]
fn nightly_transfers_that_share_two_objects_with_every_fault_by_random_walks() {
    if nightly() {
        walks(
            "two transfers sharing two objects, every fault, random walks",
            Plan::overlap().faults(1, 1, 1),
        );
    }
}

/// The nightly run: payments each way with every fault, and with two
/// handovers, of one object or of both.
#[test]
fn nightly_payments_each_way_with_every_fault_and_two_handovers() {
    if nightly() {
        holds(
            "payments each way, every fault, two handovers",
            Plan::swap().faults(1, 1, 2),
            &[],
        );
    }
}

/// The nightly run: the transfer over three objects with every fault.
#[test]
fn nightly_three_objects_with_every_fault() {
    if nightly() {
        holds(
            "three objects, every fault",
            Plan::three_way(1).faults(1, 1, 1),
            &[],
        );
    }
}

/// The nightly run: tickets that spread, with every fault.
#[test]
fn nightly_tickets_spread_with_every_fault() {
    if nightly() {
        holds(
            "tickets spread, every fault",
            Plan::spread().faults(1, 1, 1),
            &[],
        );
    }
}

/// The nightly run: payments into an object that pays a third, with a
/// handover.
#[test]
fn nightly_payments_into_one_object_across_a_handover() {
    if nightly() {
        holds(
            "payments into one object, a handover",
            Plan::hub().faults(0, 0, 1),
            &[],
        );
    }
}

/// The nightly run: a refusal for room in an action over three objects,
/// with a dropped answer and a link that closes.
#[test]
fn nightly_a_refusal_for_room_reaches_every_participant_across_a_closed_link() {
    if nightly() {
        holds(
            "three objects, room for one, a link closes",
            Plan::three_room().faults(1, 0, 0),
            &[],
        );
    }
}

/// The nightly run: random walks through a refusal for room in an action
/// over three objects, with a dropped answer and a handover. Its every
/// order passed 15 GB.
#[test]
fn nightly_a_refusal_for_room_reaches_every_participant_by_random_walks() {
    if nightly() {
        walks(
            "three objects, room for one, a handover, random walks",
            Plan::three_room().faults(0, 0, 1),
        );
    }
}

/// The nightly run: random walks through a refusal for room of one account
/// while another's leg waits, across a handover. Its every order passed
/// 15 GB.
#[test]
fn nightly_a_refusal_for_room_names_its_account_by_random_walks() {
    if nightly() {
        walks(
            "two accounts over three objects, a handover, random walks",
            Plan::two_accounts_three_ways().faults(0, 0, 1),
        );
    }
}
