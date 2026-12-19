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

/// To `order`, and not to this worker.
fn by_key(order: &[WorkerId]) -> How {
    How {
        order: Some(order.to_vec()),
        here: false,
        request: [3; 16],
        first: 0,
    }
}

fn by_load(here: bool, request: RequestId) -> How {
    How {
        order: None,
        here,
        request,
        first: 0,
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
    c.step(view(&[1, 2, 3, 4], &[]), &mut Vec::new());
    let mut out = Vec::new();
    let route = |repeat| Input::Route {
        how: by_key(&[4, 2, 3]),
        own: own(),
        repeat,
        deadline: 100,
        now: 0,
    };
    c.step(route(true), &mut out);
    let attempted = |id, target| Input::Attempted {
        id,
        target,
        failure: Some(unavailable()),
        sent: true,
        now: 1,
        own: own(),
    };
    c.step(attempted(1, 4), &mut out);
    c.step(attempted(1, 2), &mut out);
    c.step(attempted(1, 3), &mut out);
    assert_eq!(
        out,
        [
            Output::Send { id: 1, target: 4 },
            Output::Send { id: 1, target: 2 },
            Output::Send { id: 1, target: 3 },
            Output::Return(1),
        ]
    );
    // A `once` function goes to one worker, and its failure is the
    // answer.
    out.clear();
    c.step(route(false), &mut out);
    c.step(attempted(2, 4), &mut out);
    assert_eq!(out, [Output::Send { id: 2, target: 4 }, Output::Return(2)]);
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
            how: by_key(&[2, 4]),
            own: own(),
            repeat: true,
            deadline: 10,
            now: 0,
        },
        &mut out,
    );
    c.step(
        Input::Attempted {
            id: 1,
            target: 2,
            failure: Some(unavailable()),
            sent: true,
            now: 10,
            own: own(),
        },
        &mut out,
    );
    assert_eq!(out, [Output::Send { id: 1, target: 2 }, Output::Return(1)]);
}

#[test]
fn a_call_without_a_key_never_tries_a_worker_twice() {
    let mut c = calls();
    let mut out = Vec::new();
    c.step(view(&[1, 2, 3, 4, 5], &[]), &mut out);
    c.step(
        Input::Route {
            how: by_load(false, [7; 16]),
            own: own(),
            repeat: true,
            deadline: 100,
            now: 0,
        },
        &mut out,
    );
    for _ in 0..2 {
        let Some(&Output::Send { target, .. }) = out.last() else {
            panic!("{out:?}");
        };
        c.step(
            Input::Attempted {
                id: 1,
                target,
                failure: Some(unavailable()),
                sent: true,
                now: 1,
                own: own(),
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

/// A machine that routed a call with a key to 4, 2 and 3, in this order.
fn routed(repeat: bool) -> Calls {
    let mut c = calls();
    c.step(view(&[1, 2, 3, 4], &[]), &mut Vec::new());
    let route = Input::Route {
        how: by_key(&[4, 2, 3]),
        own: own(),
        repeat,
        deadline: 100,
        now: 0,
    };
    c.step(route, &mut Vec::new());
    c
}

fn step(c: &mut Calls, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    c.step(input, &mut out);
    out
}

fn ended(target: WorkerId, failure: Option<Failure>) -> Input {
    Input::Attempted {
        id: 1,
        target,
        failure,
        sent: true,
        now: 1,
        own: own(),
    }
}

fn send(target: WorkerId) -> Vec<Output> {
    vec![Output::Send { id: 1, target }]
}

/// The machine, and the first attempt of a call that goes to 4, 2 and 3
/// first and may run on worker 1, its own, if `here`.
fn routed_in(members: &[WorkerId], heard: &[WorkerId], here: bool) -> Calls {
    let mut c = calls();
    step(&mut c, view(members, &[]));
    step(&mut c, Input::Round(heard.to_vec()));
    let route = Input::Route {
        how: How {
            here,
            ..by_key(&[4, 2, 3])
        },
        own: own(),
        repeat: true,
        deadline: 100,
        now: 0,
    };
    assert_eq!(step(&mut c, route), send(4));
    c
}

#[test]
fn the_last_attempt_goes_to_a_worker_that_surely_lives() {
    let members: Vec<WorkerId> = (1..=9).collect();
    // The worker itself, if it may run the call.
    let mut c = routed_in(&members, &[7], true);
    let moved = step(&mut c, Input::Doubted(vec![4]));
    assert_eq!(moved, [send(2), send(1)].concat());
    let mut c = routed_in(&members, &[7], true);
    let next = step(&mut c, ended(4, Some(unavailable())));
    assert_eq!(next, send(2));
    let next = step(&mut c, ended(2, Some(unavailable())));
    assert_eq!(next, send(1));
    // Or one just heard, but not one that failed, came into doubt or left.
    let mut c = routed_in(&members, &[2, 4, 6, 7, 12], false);
    step(&mut c, ended(4, Some(unavailable())));
    step(&mut c, Input::Doubted(vec![6]));
    let next = step(&mut c, ended(2, Some(unavailable())));
    assert_eq!(next, send(7));
    let last = step(&mut c, ended(7, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

#[test]
fn an_attempt_that_never_went_out_does_not_count() {
    let unsent = |target| match ended(target, Some(unavailable())) {
        Input::Attempted {
            id,
            target,
            failure,
            now,
            own,
            ..
        } => Input::Attempted {
            id,
            target,
            failure,
            sent: false,
            now,
            own,
        },
        _ => unreachable!(),
    };
    let members: Vec<WorkerId> = (1..=40).collect();
    let mut c = routed_in(&members, &[], false);
    let mut at = 4;
    let mut tried = vec![at];
    // It goes on beyond the order, to each worker once, but not for ever.
    while let [Output::Send { target, .. }] = step(&mut c, unsent(at))[..] {
        at = target;
        tried.push(at);
    }
    assert_eq!(tried[..3], [4, 2, 3]);
    assert_eq!(tried.len(), PICKS);
    tried.sort_unstable();
    tried.dedup();
    assert_eq!(tried.len(), PICKS);
    // The last of them is this worker, if it may run the call.
    let mut c = routed_in(&members, &[], true);
    let mut tried = vec![4];
    while let [Output::Send { target, .. }] = step(&mut c, unsent(tried[tried.len() - 1]))[..] {
        tried.push(target);
    }
    assert_eq!(tried.len(), PICKS);
    assert!(tried.contains(&1), "{tried:?}");
    // Among such, three attempts still go out.
    let mut c = routed_in(&members, &[], false);
    assert_eq!(step(&mut c, unsent(4)), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), send(3));
    let [Output::Send { target, .. }] = step(&mut c, ended(3, Some(unavailable())))[..] else {
        panic!("a third");
    };
    let last = step(&mut c, ended(target, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

#[test]
fn a_call_moves_on_from_a_worker_in_doubt_and_takes_the_first_answer() {
    let both = || [send(2), send(3)].concat();
    // Whichever of the three answers first.
    for first in [4, 2, 3] {
        let mut c = routed(true);
        assert_eq!(step(&mut c, Input::Doubted(vec![4])), both());
        // The same news again, or other news, sends nothing.
        assert_eq!(step(&mut c, Input::Doubted(vec![4])), []);
        assert_eq!(step(&mut c, Input::Doubted(vec![2, 3, 4])), []);
        assert_eq!(step(&mut c, ended(first, None)), [Output::Return(1)]);
        assert_eq!(step(&mut c, ended(1 + first % 4, None)), []);
    }
    // A failure leaves the call to the attempts that may still answer, in
    // doubt or not, and the last one's is the call's.
    let mut c = routed(true);
    step(&mut c, Input::Doubted(vec![4]));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), []);
    assert_eq!(step(&mut c, ended(3, Some(unavailable()))), []);
    let last = step(&mut c, ended(4, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

#[test]
fn a_call_stays_when_it_may_not_repeat_or_only_workers_in_doubt_are_left() {
    let mut c = routed(false);
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), []);
    assert_eq!(step(&mut c, ended(4, None)), [Output::Return(1)]);
    let mut c = routed(true);
    assert_eq!(step(&mut c, Input::Doubted(vec![2, 3, 4])), []);
    // One of them is heard again: the call goes to that one.
    assert_eq!(step(&mut c, Input::Doubted(vec![2, 4])), send(3));
    // A failure is tried elsewhere, also on a worker in doubt.
    let failed = step(&mut c, ended(3, Some(unavailable())));
    assert_eq!(failed, send(2));
    // Nobody waits for it any more: no news sends anything.
    let mut c = routed(true);
    step(&mut c, Input::Dropped(1));
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), []);
}

#[test]
fn a_worker_is_checked_on_while_a_call_waits_for_it_that_can_go_elsewhere() {
    let mut c = routed(true);
    // The call began within the first round.
    assert_eq!(step(&mut c, Input::Round(vec![])), []);
    assert_eq!(step(&mut c, Input::Round(vec![])), [Output::CheckOn(4)]);
    assert_eq!(step(&mut c, Input::Round(vec![])), [Output::CheckOn(4)]);
    // The next attempt has its own rounds, and the last one needs none.
    step(&mut c, ended(4, Some(unavailable())));
    assert_eq!(step(&mut c, Input::Round(vec![])), []);
    assert_eq!(step(&mut c, Input::Round(vec![])), [Output::CheckOn(2)]);
    step(&mut c, ended(2, Some(unavailable())));
    step(&mut c, Input::Round(vec![]));
    assert_eq!(step(&mut c, Input::Round(vec![])), []);
    // Nor does a call that may not repeat, or a worker in doubt already.
    let mut c = routed(false);
    step(&mut c, Input::Round(vec![]));
    assert_eq!(step(&mut c, Input::Round(vec![])), []);
    let mut c = routed(true);
    step(&mut c, Input::Doubted(vec![2, 3, 4]));
    step(&mut c, Input::Round(vec![]));
    assert_eq!(step(&mut c, Input::Round(vec![])), []);
}

#[test]
fn a_worker_in_doubt_is_tried_last_until_it_is_heard_again() {
    let order = Input::Order {
        view: View::new(1, 1..=4),
        here: false,
        top: vec![4, 2, 3],
        few: TRIES,
        own: own(),
    };
    let mut c = calls();
    // A worker in doubt goes after one that is about to leave.
    step(&mut c, view(&[1, 2, 3, 4], &[(2, Health::Draining)]));
    step(&mut c, Input::Doubted(vec![4]));
    let told = |order: &[WorkerId]| vec![Output::Order(Some(order.to_vec()))];
    assert_eq!(step(&mut c, order.clone()), told(&[3, 2, 4]));
    step(&mut c, Input::Doubted(vec![]));
    assert_eq!(step(&mut c, order), told(&[4, 3, 2]));
}

#[test]
fn a_call_that_nobody_waits_for_is_not_in_flight() {
    let mut c = calls();
    step(&mut c, Input::Began(2));
    step(&mut c, Input::Began(2));
    step(&mut c, Input::Abandoned(2));
    assert_eq!(c.loads.in_flight(2), 1);
    assert_eq!(c.loads.latency(2, Duration::ZERO), None);
}

#[test]
fn the_calls_machine_obeys_the_laws_of_state_machines() {
    let mut x = 5u64;
    let mut inputs = Vec::new();
    for now in 0..300u64 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        let w = 1 + (x >> 61) % 5;
        inputs.push(match (x >> 40) % 11 {
            0 => Input::Began(w),
            1 => Input::Ended {
                worker: w,
                clock: Duration::from_millis(now),
                took: Duration::from_millis((x >> 20) % 50),
                ok: (x >> 10).is_multiple_of(2),
            },
            2 => Input::Route {
                how: if (x >> 30).is_multiple_of(2) {
                    by_key(&[2, 3, 4])
                } else {
                    by_load(true, [(x >> 50) as u8; 16])
                },
                own: own(),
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
            5 => Input::Doubted((2..=4).filter(|w| x >> (20 + w) & 1 == 1).collect()),
            6 => Input::Dropped(1 + (x >> 45) % 8),
            7 => Input::Abandoned(w),
            8 => Input::Round(vec![2, 5]),
            _ => Input::Attempted {
                id: 1 + (x >> 45) % 8,
                target: w,
                failure: (x >> 35).is_multiple_of(2).then(unavailable),
                sent: !(x >> 36).is_multiple_of(4),
                now,
                own: own(),
            },
        });
    }
    law::determinism(calls, &inputs).unwrap();
    law::whole_state(calls(), &inputs).unwrap();
}

/// Only those of `members` and `local` that go first, by listing them all.
fn healthiest(
    members: Vec<(WorkerId, Standing)>,
    local: Option<(WorkerId, Standing)>,
) -> (Vec<WorkerId>, Option<WorkerId>) {
    let Some(best) = members.iter().chain(&local).map(|&(_, h)| h).min() else {
        return (Vec::new(), None);
    };
    let members = members.into_iter().filter(|&(_, h)| h == best);
    let local = local.filter(|&(_, h)| h == best);
    (members.map(|(w, _)| w).collect(), local.map(|(w, _)| w))
}

/// A choice that looks only at the few left out is the choice from a list
/// of every worker with its health, whoever is suspected, unwell, tried or
/// loaded.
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
        let suspects: Vec<WorkerId> = (members.iter().copied())
            .filter(|&w| w != me && draws.index(5) < ill)
            .collect();
        c.step(Input::Doubted(suspects.clone()), &mut Vec::new());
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

        let list: Vec<(WorkerId, Standing)> = (healths.iter())
            .map(|(&w, &h)| (w, (suspects.contains(&w), h)))
            .filter(|(w, _)| !tried.contains(w) && (here || *w != me))
            .collect();
        let local = (here && !tried.contains(&me)).then_some((me, (false, own.me.1)));
        let (list, local) = healthiest(list, local);
        let pair = call_pair(&c.draw_key, &request, attempt);
        let expected = c.loads.choose(&list, local, own.clock, pair);
        unequal += usize::from(expected.is_some_and(|w| w != me));
        assert_eq!(c.choose(here, &tried, &request, attempt, &own), expected);
    }
    assert!(unequal > 5_000, "{unequal}");
}

/// A call that may not repeat, and whose attempt never went out, has surely
/// not run: it goes on until one goes out.
#[test]
fn a_call_that_may_not_repeat_goes_on_until_an_attempt_goes_out() {
    let mut c = calls();
    step(&mut c, view(&[1, 2, 3, 4], &[]));
    let route = Input::Route {
        how: by_key(&[4, 2, 3]),
        own: own(),
        repeat: false,
        deadline: 100,
        now: 0,
    };
    assert_eq!(step(&mut c, route), send(4));
    let unsent = Input::Attempted {
        id: 1,
        target: 4,
        failure: Some(unavailable()),
        sent: false,
        now: 1,
        own: own(),
    };
    assert_eq!(step(&mut c, unsent), send(2));
    // That one went out, so no doubt moves the call.
    assert_eq!(step(&mut c, Input::Doubted(vec![2])), []);
    let last = step(&mut c, ended(2, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

/// A worker that left the view is not tried, and a call that waits for one
/// moves on at once; a call to one that left as it went out passes on.
#[test]
fn a_call_passes_over_workers_that_left_the_view() {
    let mut c = routed_in(&[1, 2, 3, 4, 5], &[5], false);
    // 4 is lost, with 2, the next in order.
    let left = step(&mut c, view(&[1, 3, 5], &[]));
    assert_eq!(left, [send(3), send(5)].concat());
    let gone = Input::Attempted {
        id: 1,
        target: 3,
        failure: Some(Failure::new(
            FailureKind::NotFound,
            "no worker 3 in the view",
        )),
        sent: false,
        now: 1,
        own: own(),
    };
    assert_eq!(step(&mut c, gone), []);
    assert_eq!(step(&mut c, ended(5, None)), [Output::Return(1)]);
}

/// With all the workers of its key's order in doubt, a call goes to others.
#[test]
fn a_call_goes_beyond_the_workers_of_its_key_when_they_are_in_doubt() {
    let mut c = routed_in(&[1, 2, 3, 4, 5, 6], &[6], false);
    let moved = step(&mut c, Input::Doubted(vec![2, 3, 4]));
    let to = |o: &Output| match o {
        Output::Send { target, .. } => *target,
        o => panic!("{o:?}"),
    };
    let mut to: Vec<WorkerId> = moved.iter().map(to).collect();
    to.sort_unstable();
    assert_eq!(to, [5, 6]);
}

/// A call that waits long for a worker that is well has it checked on ever
/// less often, and not at all while other calls to it are answered. One
/// that says nothing is checked on in each round.
#[test]
fn a_worker_that_lives_is_checked_on_ever_less_often() {
    let mut c = routed_in(&[1, 2, 3, 4, 5], &[], false);
    let mut checks = Vec::new();
    let mut heard = vec![];
    for round in 1..=30 {
        let asked = step(&mut c, Input::Round(heard)) == [Output::CheckOn(4)];
        // It answers the probe.
        heard = if asked { vec![4] } else { vec![] };
        checks.extend(asked.then_some(round));
    }
    assert_eq!(checks, [2, 5, 8, 11, 15, 20, 26]);
    let answer = Input::Ended {
        worker: 4,
        clock: Duration::ZERO,
        took: Duration::ZERO,
        ok: true,
    };
    let mut c = routed_in(&[1, 2, 3, 4, 5], &[], false);
    for _ in 0..30 {
        assert_eq!(step(&mut c, Input::Round(vec![])), []);
        step(&mut c, answer.clone());
    }
    for _ in 0..7 {
        step(&mut c, Input::Round(vec![]));
    }
    for _ in 0..5 {
        assert_eq!(step(&mut c, Input::Round(vec![])), [Output::CheckOn(4)]);
    }
}
