//! Tests of the `calls` state machine.

use super::*;
use noxerve_machine::law;

mod refusals;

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

/// Round `n` of membership begins, which heard `heard` in the one before.
fn round(n: u64, heard: &[WorkerId]) -> Input {
    Input::Round {
        round: n,
        heard: heard.iter().map(|&w| (w, n - 1)).collect(),
        now: 0,
    }
}

/// Worker `w` answers another call: news that it lives.
fn answered(w: WorkerId) -> Input {
    Input::Ended {
        worker: w,
        clock: Duration::ZERO,
        took: Duration::ZERO,
        ok: true,
    }
}

fn unavailable() -> Failure {
    Failure::new(FailureKind::Unavailable, "no answer")
}

fn refused() -> Failure {
    Failure::refused("worker at its limit")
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
    // The last attempt goes to a worker heard since: 3 answers another call.
    c.step(answered(3), &mut out);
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
    // The workers answer other calls: the first not tried takes the last.
    for w in 2..=5 {
        c.step(answered(w), &mut out);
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
    step(&mut c, round(1, heard));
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
    // Or one heard since the call moved on, but not one that failed, came
    // into doubt or left. 7 was heard before: the last attempt waits.
    let mut c = routed_in(&members, &[2, 4, 6, 7, 12], false);
    step(&mut c, ended(4, Some(unavailable())));
    step(&mut c, Input::Doubted(vec![6]));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), []);
    // The round under way when it moved on says nothing; the next does.
    assert_eq!(step(&mut c, round(2, &[6, 7, 12])), []);
    assert_eq!(step(&mut c, round(3, &[6, 7, 12])), send(7));
    let last = step(&mut c, ended(7, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

/// Workers lost together, such as all of one site, may have been heard
/// a moment before: the last attempt goes only to a worker heard since the
/// call went into doubt, and waits for one rather than go to the next in
/// order.
#[test]
fn the_last_attempt_waits_for_a_worker_heard_since_the_call_went_into_doubt() {
    let members: Vec<WorkerId> = (1..=9).collect();
    // 3 and 7 were heard, and are lost with 4 and 2.
    let mut c = routed_in(&members, &[3, 7], false);
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), []);
    // Nobody was heard: the last attempt does not go to 3, next in order.
    let mut c = routed_in(&members, &[], false);
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), []);
}

/// A call that moved on for a failure, and not a loss, may have heard the
/// workers of another site after that, which are then lost together: the
/// last attempt goes only to a worker heard since it became due, when the
/// worker before it came into doubt.
#[test]
fn the_last_attempt_takes_news_from_when_it_became_due() {
    let members: Vec<WorkerId> = (1..=9).collect();
    let mut c = routed_in(&members, &[], false);
    // 4 refuses: the call moves on to 2.
    assert_eq!(step(&mut c, ended(4, Some(unavailable()))), send(2));
    // 7 answers another call, then 7 and 2 lose their power.
    assert_eq!(step(&mut c, answered(7)), []);
    assert_eq!(step(&mut c, round(2, &[7])), []);
    // 2 comes into doubt: the last attempt is due, and 7 was heard before.
    assert_eq!(step(&mut c, Input::Doubted(vec![2])), []);
    assert_eq!(step(&mut c, round(3, &[7])), []);
    // 5 is heard after it.
    assert_eq!(step(&mut c, round(4, &[5])), send(5));
}

/// With its last attempt waiting, a call whose workers left are gone from
/// the view ends at once, as when it has tried as many as it may.
#[test]
fn a_call_ends_at_once_when_no_worker_is_left_for_its_last_attempt() {
    let mut c = routed_in(&[1, 2, 3, 4], &[], false);
    assert_eq!(step(&mut c, ended(4, Some(unavailable()))), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), []);
    assert_eq!(step(&mut c, view(&[1, 2, 4], &[])), [Output::Return(1)]);
    // Nothing is left of it.
    assert_eq!(step(&mut c, answered(3)), []);
}

/// News costs nothing while no call waits, and for each call that waits
/// it looks at the workers heard since its last attempt became due, however
/// large the view is.
#[test]
fn news_looks_only_at_the_calls_that_wait() {
    for n in [1_000, 3_000] {
        let members: Vec<WorkerId> = (1..=n).collect();
        let mut c = calls();
        step(&mut c, view(&members, &[]));
        step(&mut c, round(1, &[]));
        for _ in 0..10 {
            step(&mut c, answered(9));
        }
        assert_eq!(c.visits, (0, 0), "{n} workers");
        // Ten calls wait for their last attempt.
        for id in 1..=10 {
            let route = Input::Route {
                how: by_key(&[4, 2, 3]),
                own: own(),
                repeat: true,
                deadline: 100,
                now: 0,
            };
            step(&mut c, route);
            let failed = |target| Input::Attempted {
                id,
                target,
                failure: Some(unavailable()),
                sent: true,
                now: 1,
                own: own(),
            };
            step(&mut c, failed(4));
            assert_eq!(step(&mut c, failed(2)), [], "{n} workers");
        }
        // A worker tried by all answers: each call looks at it, and waits on.
        assert_eq!(step(&mut c, answered(2)), [], "{n} workers");
        assert_eq!(c.visits, (10, 10), "{n} workers");
    }
}

#[test]
fn a_change_of_the_view_or_the_doubts_looks_only_at_the_calls_it_bears_on() {
    for n in [1_000, 3_000] {
        let members: Vec<WorkerId> = (1..=n).collect();
        let mut c = calls();
        step(&mut c, view(&members, &[]));
        // A hundred calls, each under way at a worker of its own.
        for w in 2..=101 {
            let route = Input::Route {
                how: by_key(&[w]),
                own: own(),
                repeat: true,
                deadline: 100,
                now: 0,
            };
            assert_eq!(step(&mut c, route).len(), 1, "{n} workers");
        }
        // A worker that runs none of them leaves, and another comes.
        let others: Vec<WorkerId> = (1..n).chain([n + 1]).collect();
        assert_eq!(step(&mut c, view(&others, &[])), [], "{n} workers");
        assert_eq!(step(&mut c, Input::Doubted(vec![n - 1])), [], "{n} workers");
        assert_eq!(c.visits, (0, 0), "{n} workers");
        // The worker of one comes into doubt: that one goes on, and is
        // looked at once more, for its last attempt now waits for news.
        let moved = step(&mut c, Input::Doubted(vec![5, n - 1]));
        assert!(
            matches!(moved[..], [Output::Send { id: 4, .. }]),
            "{n} workers"
        );
        assert_eq!(c.visits, (2, 0), "{n} workers");
    }
}

#[test]
fn an_attempt_that_never_went_out_leaves_the_last_one_not_due() {
    let mut c = calls();
    step(&mut c, view(&[1, 2, 3, 4, 5, 6, 7], &[]));
    step(&mut c, round(1, &[]));
    let route = Input::Route {
        how: by_key(&[4, 2, 3]),
        own: own(),
        repeat: true,
        deadline: 100,
        now: 0,
    };
    assert_eq!(step(&mut c, route), send(4));
    // It moves on from 4: the attempt at 2 is the last but one, and the
    // last becomes due.
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), send(2));
    // No link to 2 opens: the attempt never went out, and the next is not
    // the last.
    let unsent = Input::Attempted {
        id: 1,
        target: 2,
        failure: Some(unavailable()),
        sent: false,
        now: 1,
        own: own(),
    };
    assert_eq!(step(&mut c, unsent), send(3));
    step(&mut c, round(3, &[5]));
    // It moves on from 3: the last attempt is due from now, and 5 was heard
    // before.
    assert_eq!(step(&mut c, Input::Doubted(vec![3, 4])), []);
    assert_eq!(step(&mut c, round(5, &[6])), send(6));
}

#[test]
fn a_call_that_waits_ends_at_its_deadline() {
    let mut c = calls();
    step(&mut c, view(&[1, 2, 3, 4], &[]));
    let route = Input::Route {
        how: by_key(&[2, 3]),
        own: own(),
        repeat: true,
        deadline: 50,
        now: 0,
    };
    assert_eq!(step(&mut c, route), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), send(3));
    // Its last attempt waits for news of 4.
    assert_eq!(step(&mut c, ended(3, Some(unavailable()))), []);
    let at = |now| Input::Round {
        round: 2,
        heard: Vec::new(),
        now,
    };
    assert_eq!(step(&mut c, at(49)), []);
    assert_eq!(step(&mut c, at(50)), [Output::Return(1)]);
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
    // It goes on beyond the order, to each worker once, but not for ever;
    // the last of them waits for a worker heard since.
    while let [Output::Send { target, .. }] = step(&mut c, unsent(at))[..] {
        at = target;
        tried.push(at);
    }
    let news = (5..=40).find(|w| !tried.contains(w)).expect("a worker");
    assert_eq!(step(&mut c, answered(news)), send(news));
    tried.push(news);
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
    // If it ran this one already, the last waits for news.
    let news = (5..=40).find(|w| !tried.contains(w)).expect("a worker");
    if let [Output::Send { target, .. }] = step(&mut c, answered(news))[..] {
        tried.push(target);
    }
    assert_eq!(tried.len(), PICKS, "{tried:?}");
    assert!(tried.contains(&1), "{tried:?}");
    // Among such, three attempts still go out.
    let mut c = routed_in(&members, &[], false);
    assert_eq!(step(&mut c, unsent(4)), send(2));
    assert_eq!(step(&mut c, ended(2, Some(unavailable()))), send(3));
    assert_eq!(step(&mut c, ended(3, Some(unavailable()))), []);
    assert_eq!(step(&mut c, answered(9)), send(9));
    let last = step(&mut c, ended(9, Some(unavailable())));
    assert_eq!(last, [Output::Return(1)]);
}

#[test]
fn a_call_moves_on_from_a_worker_in_doubt_and_takes_the_first_answer() {
    // Whichever of the three answers first: the last goes out once 3 is
    // heard.
    for first in [4, 2, 3] {
        let mut c = routed(true);
        assert_eq!(step(&mut c, Input::Doubted(vec![4])), send(2));
        assert_eq!(step(&mut c, answered(3)), send(3));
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
    step(&mut c, answered(3));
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
    // After a failure, the last attempt waits for a worker that lives: 2,
    // once it is out of doubt and heard.
    assert_eq!(step(&mut c, ended(3, Some(unavailable()))), []);
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), []);
    assert_eq!(step(&mut c, answered(2)), send(2));
    // Nobody waits for it any more: no news sends anything.
    let mut c = routed(true);
    step(&mut c, Input::Dropped(1));
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), []);
}

#[test]
fn a_worker_is_checked_on_while_a_call_waits_for_it_that_can_go_elsewhere() {
    let mut c = routed(true);
    // The call began within the first round.
    assert_eq!(step(&mut c, round(1, &[])), []);
    assert_eq!(step(&mut c, round(1, &[])), [Output::CheckOn(4)]);
    assert_eq!(step(&mut c, round(1, &[])), [Output::CheckOn(4)]);
    // The next attempt has its own rounds, and the last one needs none.
    step(&mut c, ended(4, Some(unavailable())));
    assert_eq!(step(&mut c, round(1, &[])), []);
    assert_eq!(step(&mut c, round(1, &[])), [Output::CheckOn(2)]);
    step(&mut c, ended(2, Some(unavailable())));
    assert_eq!(step(&mut c, answered(3)), send(3));
    step(&mut c, round(1, &[]));
    assert_eq!(step(&mut c, round(1, &[])), []);
    // Nor does a call that may not repeat, or a worker in doubt already.
    let mut c = routed(false);
    step(&mut c, round(1, &[]));
    assert_eq!(step(&mut c, round(1, &[])), []);
    let mut c = routed(true);
    step(&mut c, Input::Doubted(vec![2, 3, 4]));
    step(&mut c, round(1, &[]));
    assert_eq!(step(&mut c, round(1, &[])), []);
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
            8 => round(now + 1, &[2, 5]),
            _ => Input::Attempted {
                id: 1 + (x >> 45) % 8,
                target: w,
                failure: match (x >> 35) % 3 {
                    0 => None,
                    1 => Some(unavailable()),
                    _ => Some(refused()),
                },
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
    // 4 is lost, with 2, the next in order; 5 was heard before.
    let left = step(&mut c, view(&[1, 3, 5], &[]));
    assert_eq!(left, send(3));
    assert_eq!(step(&mut c, answered(5)), send(5));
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
    let target = |o: &Output| match o {
        Output::Send { target, .. } => *target,
        o => panic!("{o:?}"),
    };
    let mut to: Vec<WorkerId> = moved.iter().map(target).collect();
    // 6 was heard before it moved on, and takes the last once heard again.
    to.extend(step(&mut c, answered(6)).iter().map(target));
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
    for n in 1..=30 {
        let asked = step(&mut c, round(1, &heard)) == [Output::CheckOn(4)];
        // It answers the probe.
        heard = if asked { vec![4] } else { vec![] };
        checks.extend(asked.then_some(n));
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
        assert_eq!(step(&mut c, round(1, &[])), []);
        step(&mut c, answer.clone());
    }
    for _ in 0..7 {
        step(&mut c, round(1, &[]));
    }
    for _ in 0..5 {
        assert_eq!(step(&mut c, round(1, &[])), [Output::CheckOn(4)]);
    }
}
