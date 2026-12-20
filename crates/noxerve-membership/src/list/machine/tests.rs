//! Tests of the list's state machine over a few copies: when one asks, that
//! copies end with the same list, and what each of them hears.

use std::collections::VecDeque;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::reconcile::{Limits, Message};

use super::{Input, List, Output};
use crate::list::State;
use crate::wire::{Meta, Status, Update};

const PATIENCE: u64 = 5;

fn update(id: WorkerId, incarnation: u64, status: Status) -> Update {
    Update {
        id,
        incarnation,
        status,
        addr: format!("/ip4/10.0.0.{id}/udp/7000/quic-v1"),
        meta: Meta::from([("service".into(), "orders".into())]),
        accuser: None,
    }
}

fn step(list: &mut List, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    list.step(input, &mut out);
    out
}

/// A list that holds members 1 to `n`, all in its view.
fn list(n: u64) -> List {
    let mut list = List::founded(Limits::default(), PATIENCE);
    for id in 1..=n {
        step(&mut list, Input::Learned(update(id, 0, Status::Alive)));
        step(&mut list, Input::Entered(id));
    }
    list
}

/// Delivers what `out` sends from `a` (member 1) to `b` (member 2), and all
/// that follows. Returns what each tells, and the bytes sent.
fn run(a: &mut List, b: &mut List, out: Vec<Output>) -> ([Vec<Output>; 2], u64) {
    let mut told = [Vec::new(), Vec::new()];
    let mut bytes = 0;
    let mut sent: VecDeque<(usize, Message<_, _>)> = VecDeque::new();
    let mut sort = |by: usize, out: Vec<Output>, sent: &mut VecDeque<_>| {
        for o in out {
            match o {
                Output::Send(_, message) => {
                    bytes += message.weight();
                    sent.push_back((by, message));
                }
                o => told[by].push(o),
            }
        }
    };
    sort(0, out, &mut sent);
    while let Some((by, message)) = sent.pop_front() {
        let to = if by == 0 { &mut *b } else { &mut *a };
        let out = step(to, Input::Received(by as u64 + 1, message));
        sort(1 - by, out, &mut sent);
    }
    (told, bytes)
}

/// A copy asks in the round in which a digest differed for the last time
/// that it waits for, whatever equal ones came between, and then waits as
/// long again.
#[test]
fn it_asks_after_some_rounds_in_which_a_digest_differed() {
    let (mut a, other) = (list(30), list(31).digest());
    let equal = a.digest();
    let mut asked = Vec::new();
    for round in 0..30 {
        // Two members show their digests in each round, and in every third
        // round both are equal.
        let shown = if round % 3 == 2 { equal } else { other };
        for (from, digest) in [(2, shown), (3, equal), (4, shown)] {
            if !step(&mut a, Input::Showed(from, digest)).is_empty() {
                asked.push((round, from));
                // It ends the exchange: a closed link would not, as the
                // comparison is asked again once the link may open. The
                // member comes back at once, as a later start of itself.
                step(&mut a, Input::Gone(from));
                step(&mut a, Input::Entered(from));
            }
        }
        step(&mut a, Input::Round);
    }
    assert_eq!(asked, [(6, 2), (13, 2), (21, 2), (28, 2)]);
}

/// News that one copy missed costs as much as it weighs, not the list.
#[test]
fn a_missed_member_is_found_for_little() {
    for behind in [true, false] {
        let (mut a, mut b) = (list(60), list(60));
        let new = update(77, 3, Status::Alive);
        step(
            if behind { &mut b } else { &mut a },
            Input::Learned(new.clone()),
        );
        let out = step(&mut a, Input::Returned(2));
        let (told, bytes) = run(&mut a, &mut b, out);
        let (hears, from) = if behind { (0, 2) } else { (1, 1) };
        assert_eq!(told[hears], [Output::Heard(from, vec![new])]);
        assert_eq!(told[1 - hears], []);
        assert_eq!(a.digest(), b.digest());
        assert!(bytes < 3_000, "{bytes}");
    }
}

/// A verdict from the other side of a cut makes both lists equal at once,
/// and the view hears who said so. The member's refutation wins in both.
#[test]
fn a_verdict_in_a_list_is_heard_once_and_refuted() {
    let (mut a, mut b) = (list(9), list(9));
    let dead = update(7, 0, Status::Dead);
    step(&mut b, Input::Learned(dead.clone()));
    let out = step(&mut a, Input::Returned(2));
    let (told, _) = run(&mut a, &mut b, out);
    assert_eq!(told, [vec![Output::Heard(2, vec![dead])], vec![]]);
    assert_eq!(a.digest(), b.digest());
    let alive = update(7, 1, Status::Alive);
    for list in [&mut a, &mut b] {
        step(list, Input::Learned(alive.clone()));
        let entry = list.content().get(&7).expect("member 7");
        assert_eq!((entry.incarnation(), entry.state()), (1, State::Alive));
    }
}

/// A worker that joins takes the whole list, and hears of every member.
#[test]
fn a_joining_worker_takes_the_list() {
    let mut a = List::joining(Limits::default(), PATIENCE);
    let mut b = list(40);
    let other = b.digest();
    for _ in 0..20 {
        assert_eq!(step(&mut a, Input::Showed(2, other)), []);
        step(&mut a, Input::Round);
    }
    let out = step(&mut a, Input::Admitted(vec![2]));
    let (told, _) = run(&mut a, &mut b, out);
    let heard = told[0].iter().filter_map(|o| match o {
        Output::Heard(2, updates) => Some(updates.len()),
        _ => None,
    });
    assert_eq!(heard.sum::<usize>(), 40);
    assert_eq!(told[0].last(), Some(&Output::Whole));
    assert_eq!(a.digest(), b.digest());
}

/// Delivers every message between `lists`, member `i + 1` at place `i`,
/// starting with `out` of member `from`, until none is under way. Returns
/// what each tells.
fn settle(lists: &mut [&mut List], from: WorkerId, out: Vec<Output>) -> Vec<Vec<Output>> {
    let mut told = vec![Vec::new(); lists.len()];
    let mut sent: VecDeque<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
    while let Some((by, o)) = sent.pop_front() {
        match o {
            Output::Send(to, message) => {
                let out = step(lists[to as usize - 1], Input::Received(by, message));
                sent.extend(out.into_iter().map(|o| (to, o)));
            }
            o => told[by as usize - 1].push(o),
        }
    }
    told
}

/// A member that every copy forgot does not come back alive from a list
/// that is older than its verdict, of any incarnation up to it; only a
/// newer incarnation brings it back, everywhere.
#[test]
fn a_forgotten_member_comes_back_only_with_a_newer_incarnation() {
    for verdict in [Status::Dead, Status::Left] {
        for k in 0..3 {
            for j in 0..=k + 1 {
                let (mut a, mut b, mut old) = (list(9), list(9), list(9));
                for l in [&mut a, &mut b] {
                    step(l, Input::Learned(update(7, k, verdict)));
                    step(l, Input::Forgot(7));
                    assert!(l.content().get(&7).is_some_and(|e| e.is_forgotten()));
                }
                step(&mut old, Input::Learned(update(7, j, Status::Alive)));
                let back = j > k;
                let out = step(&mut a, Input::Returned(3));
                let mut told = settle(&mut [&mut a, &mut b, &mut old], 1, out);
                let out = step(&mut b, Input::Returned(1));
                let more = settle(&mut [&mut a, &mut b, &mut old], 2, out);
                for (all, some) in told.iter_mut().zip(more) {
                    all.extend(some);
                }
                for l in [&a, &b, &old] {
                    let entry = l.content().get(&7).expect("member 7");
                    assert_eq!(entry.state() == State::Alive, back, "{verdict:?} {k} {j}");
                    assert_eq!(entry.is_forgotten(), !back);
                }
                assert_eq!(a.digest(), old.digest());
                // The copies that forgot hear of it alive only if it is back.
                let alive = told[..2].iter().flatten().any(|o| match o {
                    Output::Heard(_, updates) => updates
                        .iter()
                        .any(|u| u.id == 7 && u.status == Status::Alive),
                    _ => false,
                });
                assert_eq!(alive, back);
            }
        }
    }
}

/// A member that returns while the copy asks another is asked once that
/// exchange ended: the comparison waits, it is not lost.
#[test]
fn a_comparison_asked_while_busy_starts_once_free() {
    let (mut a, mut b, mut c) = (list(30), list(31), list(32));
    let first = step(&mut a, Input::Returned(2));
    assert!(
        matches!(first.as_slice(), [Output::Send(2, _)]),
        "{first:?}"
    );
    assert_eq!(step(&mut a, Input::Returned(3)), []);
    let told = settle(&mut [&mut a, &mut b, &mut c], 1, first);
    assert_eq!(a.digest(), c.digest(), "it asked 3 after 2");
    let heard = told[0].iter().map(|o| match o {
        Output::Heard(from, updates) => (*from, updates[0].id),
        o => panic!("{o:?}"),
    });
    assert_eq!(heard.collect::<Vec<_>>(), [(2, 31), (3, 32)]);
}
