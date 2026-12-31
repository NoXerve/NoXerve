//! Orders of the register model that once broke a law, step by step, and
//! then to the end: no law breaks on the way, and every operation ends.

use noxerve_check::register_model::{Action, RegisterModel, Script, World};
use noxerve_replication::register::Request;
use stateright::{Expectation, Model};

/// Three clients over a set of three that grows to five, with replicas that
/// lose their state.
fn three_to_five() -> RegisterModel {
    RegisterModel {
        replicas: 5,
        old: Some(3),
        kills: true,
        max_number: 8,
        ..RegisterModel::new(
            [
                vec![Script::Write, Script::Read],
                vec![Script::Write, Script::Read],
                vec![Script::Cas, Script::Read],
            ],
            4,
            3,
        )
    }
}

/// A step as the orders below name it: a message by its sender, receiver,
/// kind and request number.
fn name(action: &Action) -> String {
    let (what, e) = match action {
        Action::Deliver(e) => ("Deliver", e),
        Action::Duplicate(e) => ("Duplicate", e),
        Action::Lose(e) => ("Lose", e),
        Action::LoseReply(e) => ("LoseReply", e),
        Action::FailStore(e) => ("FailStore", e),
        other => return format!("{other:?}"),
    };
    let request = format!("{:?}", e.request);
    let kind = request.split([' ', '(']).next().unwrap_or_default();
    let id = e.request.id();
    format!(
        "{what} {}>{} {kind} {}.{}.{}",
        e.from, e.to, id.incarnation, id.op, id.attempt
    )
}

fn step(m: &RegisterModel, w: &World, of: impl Fn(&Action) -> bool) -> Option<(Action, World)> {
    let mut actions = Vec::new();
    m.actions(w, &mut actions);
    let action = actions.into_iter().find(of)?;
    let next = m.next_state(w, action.clone());
    let next = next.expect("an action that was offered");
    for p in m.properties() {
        let holds = !matches!(p.expectation, Expectation::Always) || (p.condition)(m, &next);
        let now = || m.describe(&next);
        assert!(holds, "{}, after {action:?}:\n{}", p.name, now());
    }
    Some((action, next))
}

/// Takes the steps of `order`, and then, without another fault, whatever is
/// left. Returns the steps taken.
fn runs_to_the_end(order: &[&str]) -> Vec<Action> {
    let m = three_to_five();
    let (mut w, mut steps) = (m.init_states().swap_remove(0), Vec::new());
    for next in order {
        let after = step(&m, &w, |a| name(a) == *next);
        let (action, after) = after.unwrap_or_else(|| panic!("no {next}:\n{}", m.describe(&w)));
        steps.push(action);
        w = after;
    }
    for _ in 0..1_000 {
        let next = step(&m, &w, |a| {
            use Action::{Deliver, Hear, Start, Tick};
            matches!(a, Deliver(_) | Hear(..) | Start(_) | Tick(_))
        });
        match next {
            Some((action, next)) => {
                steps.push(action);
                w = next;
            }
            None => break,
        }
    }
    let open = w.history().iter().filter(|o| o.ret.is_none()).count();
    // What a killed client ran stays open.
    let killed = order.iter().filter(|s| s.starts_with("Kill")).count();
    assert!(open <= killed, "{}", m.describe(&w));
    steps
}

/// Replicas 1 and 3 sealed a growth and lost their state, one after the
/// other, and replica 2, which the growth did not reach, tells them of the
/// old set alone. They recover once they hear of the new one.
#[test]
fn replicas_that_were_told_of_the_old_set_hear_of_the_growth() {
    let _ = runs_to_the_end(TOLD_OF_THE_OLD_SET);
}

/// Replica 2 sealed a growth and lost its state; replica 1 recorded its
/// recovery, and seals the same growth much later, when another is decided
/// and the key is in use on the new set. The two seals are no quorum: the
/// reply of replica 1 names the recovery, and the growth that reads it does
/// not count the seal that was lost, so it never installs the empty value
/// that those two sealed.
#[test]
fn a_seal_that_was_lost_decides_no_growth() {
    let steps = runs_to_the_end(A_SEAL_THAT_WAS_LOST);
    let mut installed = steps.iter().filter_map(|a| match a {
        Action::Deliver(e) => match &e.request {
            Request::Install { value, .. } => Some(value),
            _ => None,
        },
        _ => None,
    });
    assert!(installed.all(Option::is_some), "{steps:#?}");
}

/// The start of that order, up to the loss, and then `seals` before or after
/// the recovery of replica 2.
fn seals_by_two(first: bool) -> Vec<Action> {
    let at = A_SEAL_THAT_WAS_LOST
        .iter()
        .position(|s| *s == "Forget(2, 1)");
    let mut order = A_SEAL_THAT_WAS_LOST[..=at.expect("the loss")].to_vec();
    let recovers = ["Deliver 2>1 Recover 2.1.0", "Deliver 2>3 Recover 2.1.0"];
    let seal = "Deliver 30>1 Seal 1.2.1";
    match first {
        true => order.extend([seal, recovers[0], recovers[1]]),
        false => order.extend([recovers[0], recovers[1], seal]),
    }
    runs_to_the_end(&order)
}

/// The client has replica 2's answer, and replica 1 seals after it recorded
/// the recovery. Its answer names that, so the two are no quorum, and the
/// growth has to bid again: an install now would move replicas before the
/// growth is decided.
#[test]
fn a_seal_before_a_loss_does_not_count_with_one_after_it() {
    seals_by_two(false);
}

/// Replica 1 seals before it records the recovery. Its answer names none,
/// and the two seals do decide the growth: the recovery reads replica 1
/// after that, and finds the seal.
#[test]
fn a_seal_lost_after_the_decision_is_found_by_the_recovery() {
    seals_by_two(true);
}

const TOLD_OF_THE_OLD_SET: &[&str] = &[
    "Start(20)",
    "Start(30)",
    "Deliver 30>4 Prepare 1.1.1",
    "Deliver 30>5 Prepare 1.1.1",
    "Start(10)",
    "Deliver 10>3 Query 1.1.0",
    "Deliver 20>1 Query 1.1.0",
    "Deliver 30>3 Prepare 1.1.1",
    "Deliver 10>1 Query 1.1.0",
    "Deliver 10>3 Store 1.1.0",
    "Deliver 10>1 Store 1.1.0",
    "Start(10)",
    "Deliver 10>3 Query 1.2.0",
    "Deliver 10>1 Query 1.2.0",
    "Deliver 30>1 Prepare 1.1.1",
    "Deliver 20>2 Query 1.1.0",
    "Deliver 30>2 Prepare 1.1.1",
    "Deliver 30>4 Freeze 1.2.0",
    "Deliver 30>5 Freeze 1.2.0",
    "Deliver 30>3 Freeze 1.2.0",
    "Deliver 30>1 Freeze 1.2.0",
    "Deliver 30>3 Freeze 1.2.1",
    "Deliver 30>1 Freeze 1.2.1",
    "Deliver 30>3 Seal 1.2.1",
    "Lose 20>3 Query 1.1.0",
    "Deliver 30>1 Seal 1.2.1",
    "Deliver 30>4 Install 1.2.2",
    "Deliver 30>5 Install 1.2.2",
    "Deliver 30>3 Install 1.2.2",
    "Deliver 30>4 Prepare 1.1.2",
    "Deliver 30>5 Prepare 1.1.2",
    "Deliver 30>3 Prepare 1.1.2",
    "Start(30)",
    "Deliver 30>4 Query 1.3.0",
    "Deliver 30>5 Query 1.3.0",
    "Deliver 30>3 Query 1.3.0",
    "Forget(1, 2)",
    "Deliver 1>2 Recover 2.1.0",
    "Deliver 30>1 Prepare 1.1.2",
    "Forget(3, 2)",
];

const A_SEAL_THAT_WAS_LOST: &[&str] = &[
    "Start(30)",
    "Deliver 30>2 Prepare 1.1.1",
    "Deliver 30>1 Prepare 1.1.1",
    "Deliver 30>4 Prepare 1.1.1",
    "Deliver 30>3 Prepare 1.1.1",
    "Deliver 30>5 Prepare 1.1.1",
    "Deliver 30>2 Freeze 1.2.0",
    "Deliver 30>1 Freeze 1.2.0",
    "FailStore 30>4 Freeze 1.2.0",
    "Deliver 30>3 Freeze 1.2.0",
    "Deliver 30>2 Freeze 1.2.1",
    "Deliver 30>1 Freeze 1.2.1",
    "Deliver 30>2 Seal 1.2.1",
    "Forget(2, 1)",
    "Start(10)",
    "Deliver 2>1 Recover 2.1.0",
    "Deliver 2>3 Recover 2.1.0",
    "Deliver 10>2 Query 1.1.0",
    "Deliver 10>3 Query 1.1.0",
    "Deliver 10>2 Store 1.1.0",
    "Deliver 10>3 Store 1.1.0",
    "Deliver 10>1 Store 1.1.0",
    "Deliver 10>5 Freeze 1.2.0",
    "Deliver 10>2 Freeze 1.2.0",
    "Deliver 10>3 Freeze 1.2.0",
    "Deliver 10>2 Freeze 1.2.1",
    "Deliver 10>3 Freeze 1.2.1",
    "Deliver 10>2 Seal 1.2.1",
    "Duplicate 30>3 Freeze 1.2.1",
    "Deliver 10>3 Seal 1.2.1",
    "Deliver 10>5 Install 1.2.2",
    "Deliver 10>2 Install 1.2.2",
    "Deliver 10>3 Install 1.2.2",
    "Restart(2)",
    "Deliver 10>5 Prepare 1.1.1",
    "Deliver 10>2 Prepare 1.1.1",
    "Deliver 10>3 Prepare 1.1.1",
    "Deliver 10>5 Store 1.1.1",
    "Deliver 10>2 Store 1.1.1",
    "Deliver 10>3 Store 1.1.1",
    "Kill(30)",
    "Start(10)",
    "Deliver 10>5 Query 1.3.0",
    "Deliver 10>2 Query 1.3.0",
    "Deliver 10>3 Query 1.3.0",
    "Deliver 30>3 Freeze 1.2.1",
    "Deliver 30>3 Freeze 1.2.2",
    "Deliver 30>3 Seal 1.2.1",
    "Deliver 30>2 Freeze 1.2.2",
    "Deliver 30>1 Seal 1.2.1",
];
