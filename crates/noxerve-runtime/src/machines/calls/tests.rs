//! Tests of the `calls` state machine.

use super::*;
use noxerve_machine::law;

fn calls() -> Calls {
    Calls::new(DrawKey::derive(b"calls"), LoadConfig::default())
}

fn own() -> Own {
    Own {
        me: (1, Health::Serving),
        clock: Duration::ZERO,
    }
}

/// The view `members`, all serving but `unwell`.
fn view(members: &[WorkerId], unwell: &[(WorkerId, Health)]) -> Input {
    Input::View {
        view: View::new(1, members.iter().copied()),
        unwell: unwell.to_vec(),
    }
}

fn unavailable() -> Failure {
    Failure::new(FailureKind::Unavailable, "no answer")
}

#[test]
fn a_call_that_may_repeat_tries_the_next_worker_in_rank_up_to_three() {
    let mut c = calls();
    let mut out = Vec::new();
    let route = |repeat| Input::Route {
        how: How::Key(vec![4, 2, 3]),
        repeat,
        deadline: 100,
        now: 0,
    };
    c.step(route(true), &mut out);
    let attempted = |id| Input::Attempted {
        id,
        failure: Some(unavailable()),
        now: 1,
        own: None,
    };
    c.step(attempted(1), &mut out);
    c.step(attempted(1), &mut out);
    c.step(attempted(1), &mut out);
    assert_eq!(
        out,
        [
            Output::Send {
                id: 1,
                target: 4,
                more: true
            },
            Output::Send {
                id: 1,
                target: 2,
                more: true
            },
            Output::Send {
                id: 1,
                target: 3,
                more: false
            },
            Output::Return(1),
        ]
    );
    // A `once` function goes to one worker, and its failure is the
    // answer.
    out.clear();
    c.step(route(false), &mut out);
    c.step(attempted(2), &mut out);
    assert_eq!(
        out,
        [
            Output::Send {
                id: 2,
                target: 4,
                more: false
            },
            Output::Return(2)
        ]
    );
}

#[test]
fn a_retry_stops_at_the_deadline_and_a_draining_worker_goes_last() {
    let mut c = calls();
    let mut out = Vec::new();
    c.step(view(&[1, 2, 4], &[(4, Health::Draining)]), &mut out);
    let order = Input::Order {
        view: View::new(1, [1, 2, 4]),
        here: false,
        top: vec![4, 2],
        few: TRIES,
        own: own(),
    };
    c.step(order, &mut out);
    assert_eq!(out.pop(), Some(Output::Order(Some(vec![2, 4]))));
    c.step(
        Input::Route {
            how: How::Key(vec![2, 4]),
            repeat: true,
            deadline: 10,
            now: 0,
        },
        &mut out,
    );
    c.step(
        Input::Attempted {
            id: 1,
            failure: Some(unavailable()),
            now: 10,
            own: None,
        },
        &mut out,
    );
    assert_eq!(
        out,
        [
            Output::Send {
                id: 1,
                target: 2,
                more: true
            },
            Output::Return(1)
        ]
    );
}

#[test]
fn a_call_without_a_key_never_tries_a_worker_twice() {
    let mut c = calls();
    let mut out = Vec::new();
    c.step(view(&[1, 2, 3, 4, 5], &[]), &mut out);
    c.step(
        Input::Route {
            how: How::Any {
                here: false,
                request: [7; 16],
                own: own(),
            },
            repeat: true,
            deadline: 100,
            now: 0,
        },
        &mut out,
    );
    for _ in 0..2 {
        c.step(
            Input::Attempted {
                id: 1,
                failure: Some(unavailable()),
                now: 1,
                own: Some(own()),
            },
            &mut out,
        );
    }
    let targets: Vec<WorkerId> = out
        .iter()
        .filter_map(|o| match o {
            Output::Send { target, .. } => Some(*target),
            _ => None,
        })
        .collect();
    assert_eq!(targets.len(), 3);
    assert!(!targets.contains(&1));
    let mut unique = targets.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 3, "{targets:?}");
}

#[test]
fn the_calls_machine_obeys_the_laws_of_state_machines() {
    let mut x = 5u64;
    let mut inputs = Vec::new();
    for now in 0..300u64 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        let w = 1 + (x >> 61) % 5;
        inputs.push(match (x >> 40) % 7 {
            0 => Input::Began(w),
            1 => Input::Ended {
                worker: w,
                clock: Duration::from_millis(now),
                took: Duration::from_millis((x >> 20) % 50),
                ok: (x >> 10).is_multiple_of(2),
            },
            2 => Input::Route {
                how: if (x >> 30).is_multiple_of(2) {
                    How::Key(vec![2, 3, 4])
                } else {
                    How::Any {
                        here: true,
                        request: [(x >> 50) as u8; 16],
                        own: own(),
                    }
                },
                repeat: (x >> 33).is_multiple_of(2),
                deadline: now + 20,
                now,
            },
            3 => Input::Order {
                view: View::new(1, 1..=5),
                here: false,
                top: vec![5, 4, 3, 2],
                few: 3,
                own: own(),
            },
            4 => view(&[1, 2, 3, 4], &[(1 + (x >> 22) % 4, Health::Draining)]),
            _ => Input::Attempted {
                id: 1 + (x >> 45) % 8,
                failure: (x >> 35).is_multiple_of(2).then(unavailable),
                now,
                own: Some(own()),
            },
        });
    }
    law::determinism(calls, &inputs).unwrap();
    law::whole_state(calls(), &inputs).unwrap();
}

/// Only the healthiest of `members` and `local`, by listing them all.
fn healthiest(
    members: Vec<(WorkerId, Health)>,
    local: Option<(WorkerId, Health)>,
) -> (Vec<WorkerId>, Option<WorkerId>) {
    let Some(best) = members.iter().chain(&local).map(|&(_, h)| h).min() else {
        return (Vec::new(), None);
    };
    let members = members.into_iter().filter(|&(_, h)| h == best);
    let local = local.filter(|&(_, h)| h == best);
    (members.map(|(w, _)| w).collect(), local.map(|(w, _)| w))
}

/// A choice that looks only at the few left out is the choice from a list
/// of every worker with its health, whoever is unwell, tried or loaded.
#[test]
fn a_choice_is_the_one_from_the_whole_list() {
    let mut draws = noxerve_placement::balance::Rng::new(7);
    let mut unequal = 0;
    for round in 0..20_000u64 {
        let n = 1 + draws.index(9) as u64;
        let ill = draws.index(4);
        let healths: BTreeMap<WorkerId, Health> = (1..=n)
            .map(|w| {
                let health = match draws.index(6) {
                    d if d >= 2 * ill => Health::Serving,
                    d if d % 2 == 0 => Health::Degraded,
                    _ => Health::Draining,
                };
                (w, health)
            })
            .collect();
        let me = 1 + draws.index(n as usize) as u64;
        let own = Own {
            me: (me, healths[&me]),
            clock: Duration::from_millis(round),
        };
        let unwell: Vec<(WorkerId, Health)> = (healths.iter())
            .map(|(&w, &h)| (w, h))
            .filter(|&(w, h)| w != me && h != Health::Serving)
            .collect();
        let mut c = calls();
        let members: Vec<WorkerId> = healths.keys().copied().collect();
        c.step(view(&members, &unwell), &mut Vec::new());
        for _ in 0..draws.index(8) {
            let w = 1 + draws.index(n as usize) as u64;
            c.step(Input::Began(w), &mut Vec::new());
        }
        let tried: Vec<WorkerId> = members
            .iter()
            .copied()
            .filter(|_| draws.index(4) == 0)
            .collect();
        let here = draws.index(2) == 0;
        let (request, attempt) = ([round as u8; 16], draws.index(3) as u32);

        let list: Vec<(WorkerId, Health)> = (healths.iter())
            .map(|(&w, &h)| (w, h))
            .filter(|(w, _)| !tried.contains(w) && (here || *w != me))
            .collect();
        let local = (here && !tried.contains(&me)).then_some(own.me);
        let (list, local) = healthiest(list, local);
        let pair = call_pair(&c.draw_key, &request, attempt);
        let expected = c.loads.choose(&list, local, own.clock, pair);
        unequal += usize::from(expected.is_some_and(|w| w != me));
        assert_eq!(c.choose(here, &tried, &request, attempt, &own), expected);
    }
    assert!(unequal > 5_000, "{unequal}");
}
