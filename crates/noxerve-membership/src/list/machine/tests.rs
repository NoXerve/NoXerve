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

/// A list that holds members 1 to `n`.
fn list(n: u64) -> List {
    let mut list = List::founded(Limits::default(), PATIENCE);
    for id in 1..=n {
        step(&mut list, Input::Learned(update(id, 0, Status::Alive)));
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

/// A copy asks once every digest differed for as many rounds as it waits,
/// and an equal one starts the count again.
#[test]
fn it_asks_when_every_digest_differs_for_some_rounds() {
    let (mut a, other) = (list(30), list(31).digest());
    let equal = a.digest();
    let mut asks_after = |shown: &[bool]| {
        let mut asked = None;
        for (round, &same) in shown.iter().enumerate() {
            let digest = if same { equal } else { other };
            if !step(&mut a, Input::Showed(2, digest)).is_empty() {
                asked.get_or_insert(round as u64);
                step(&mut a, Input::Closed(2));
            }
            step(&mut a, Input::Round);
        }
        step(&mut a, Input::Showed(2, equal));
        asked
    };
    assert_eq!(asks_after(&[false; 8]), Some(PATIENCE));
    assert_eq!(asks_after(&[false; 5]), None);
    let mut late = [false; 12];
    late[3] = true;
    assert_eq!(asks_after(&late), Some(4 + PATIENCE));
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
