use super::*;
use noxerve_machine::law;

mod group;
mod scale;

fn start(maps: &[&str], workers: &[WorkerId], width: usize) -> (Leave, Vec<Output>) {
    let mut m = Leave::default();
    let out = step(
        &mut m,
        Input::Start {
            maps: maps.iter().map(|m| (*m).to_string()).collect(),
            workers: workers.to_vec(),
            width,
        },
    );
    (m, out)
}

fn step(m: &mut Leave, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    m.step(input, &mut out);
    out
}

fn answer(from: WorkerId, question: u64, equal: bool) -> Input {
    Input::Answer {
        from,
        question,
        equal,
    }
}

/// The attempt and its questions, in the order of the maps, if `out` is one
/// first question to `to` about each map.
fn asked<const N: usize>(out: &[Output], to: WorkerId) -> (u64, [u64; N]) {
    let [
        Output::Ask {
            to: who,
            attempt,
            questions,
        },
    ] = out
    else {
        panic!("not one attempt: {out:?}");
    };
    assert_eq!(*who, to);
    let numbers: Vec<u64> = questions.keys().copied().collect();
    (*attempt, numbers.try_into().unwrap())
}

/// The question that follows the entries, if `out` sends those that the
/// answer to `question` showed to be missing.
fn told(out: &[Output], question: u64) -> u64 {
    let [Output::Tell { answered, next }] = out else {
        panic!("nothing was told: {out:?}");
    };
    assert_eq!(*answered, question);
    *next
}

#[test]
fn one_worker_that_holds_every_map_ends_the_leave() {
    let (mut m, out) = start(&["a", "b"], &[2, 3], 1);
    let (_, [a, b]) = asked(&out, 2);
    assert_eq!(step(&mut m, answer(2, a, true)), []);
    // It lacks entries of `b`: the answer after they were sent counts.
    let next = told(&step(&mut m, answer(2, b, false)), b);
    let out = step(&mut m, answer(2, next, false));
    assert_eq!(out, [Output::Over(Some(2))]);
    assert_eq!(step(&mut m, Input::Tick), []);
}

#[test]
fn two_workers_that_hold_one_map_each_are_not_one_that_holds_both() {
    let (mut m, out) = start(&["a", "b"], &[2, 3], 2);
    let (_, [a2, _]) = asked(&out[..1], 2);
    let (_, [a3, b3]) = asked(&out[1..], 3);
    assert_eq!(step(&mut m, answer(2, a2, true)), []);
    assert_eq!(step(&mut m, answer(3, b3, true)), []);
    assert_eq!(step(&mut m, Input::Gone(2)), []);
    assert_eq!(step(&mut m, answer(3, a3, true)), [Output::Over(Some(3))]);
}

#[test]
fn a_worker_that_leaves_too_counts_for_nothing() {
    let (mut m, out) = start(&["a"], &[2, 3], 1);
    let (_, [question]) = asked(&out, 2);
    let leaves = Input::Leaves { from: 2, question };
    asked::<1>(&step(&mut m, leaves), 3);
    assert_eq!(step(&mut m, answer(2, question, true)), []);
    assert_eq!(step(&mut m, Input::Gone(3)), [Output::Over(None)]);
}

/// A worker left the view and came back, and was asked again on another
/// link; the answer to the first question comes late. It shows nothing
/// about the entries, and nor does the first answer on the new link.
#[test]
fn a_late_answer_from_before_a_rejoin_is_no_proof() {
    let (mut m, out) = start(&["a"], &[2], 1);
    step(&mut m, Input::Joined(3));
    let (_, [first]) = asked(&out, 2);
    asked::<1>(&step(&mut m, Input::Gone(2)), 3);
    step(&mut m, Input::Joined(2));
    let (_, [second]) = asked(&step(&mut m, Input::Gone(3)), 2);

    assert_eq!(step(&mut m, answer(2, first, false)), []);
    let third = told(&step(&mut m, answer(2, second, false)), second);
    let out = step(&mut m, answer(2, third, false));
    assert_eq!(out, [Output::Over(Some(2))]);
}

/// Two questions about one map are out on one link. The answers to both
/// were given before the entries came.
#[test]
fn of_two_questions_about_one_map_only_the_one_after_the_entries_is_proof() {
    let (mut m, out) = start(&["a"], &[2], 1);
    step(&mut m, Input::Joined(3));
    let (_, [first]) = asked(&out, 2);
    step(&mut m, Input::Gone(2));
    step(&mut m, Input::Joined(2));
    let (_, [second]) = asked(&step(&mut m, Input::Gone(3)), 2);

    let third = told(&step(&mut m, answer(2, second, false)), second);
    for earlier in [first, second] {
        assert_eq!(step(&mut m, answer(2, earlier, false)), []);
        let leaves = Input::Leaves {
            from: 2,
            question: earlier,
        };
        assert_eq!(step(&mut m, leaves), []);
    }
    // Nor is another worker's answer to it.
    assert_eq!(step(&mut m, answer(3, third, true)), []);
    let out = step(&mut m, answer(2, third, false));
    assert_eq!(out, [Output::Over(Some(2))]);
}

#[test]
fn a_worker_is_tried_three_times_before_the_leave_ends_without_it() {
    let (mut m, mut out) = start(&["a"], &[2], 1);
    let mut before = None;
    for _ in 1..TRIES {
        let (attempt, [question]) = asked(&out, 2);
        // What it was told before the link closed counts for nothing.
        told(&step(&mut m, answer(2, question, false)), question);
        // That an earlier attempt lost its link costs this one nothing.
        if let Some(before) = before.replace(attempt) {
            assert_eq!(step(&mut m, Input::Lost(before)), []);
        }
        assert_eq!(step(&mut m, Input::Lost(attempt)), []);
        assert_eq!(step(&mut m, Input::Lost(attempt)), []);
        for _ in 1..REST_TICKS {
            assert_eq!(step(&mut m, Input::Tick), []);
        }
        out = step(&mut m, Input::Tick);
    }
    let (attempt, [_]) = asked(&out, 2);
    let out = step(&mut m, Input::Lost(attempt));
    assert_eq!(out, [Output::Over(None)]);
}

#[test]
fn alone_the_leave_ends_at_once_and_a_newcomer_is_asked_while_it_runs() {
    assert_eq!(start(&["a"], &[], 3).1, [Output::Over(None)]);
    let (mut m, out) = start(&["a"], &[2], 1);
    let (attempt, [_]) = asked(&out, 2);
    assert_eq!(step(&mut m, Input::Joined(3)), []);
    asked::<1>(&step(&mut m, Input::Lost(attempt)), 3);
}

/// A worker that leaves before its join is done asks the members once
/// it is, and gives up after some requests that nobody answers.
#[test]
fn a_worker_that_still_joins_waits_for_the_members() {
    let start = || Input::Start {
        maps: ["a".to_string()].into(),
        workers: Vec::new(),
        width: 1,
    };
    let mut m = Leave::default();
    step(&mut m, Input::Joining(2));
    assert_eq!(step(&mut m, Input::AsksToJoin), []);
    assert_eq!(step(&mut m, start()), []);
    let mut unanswered = m.clone();
    asked::<1>(&step(&mut m, Input::Joined(3)), 3);
    assert_eq!(step(&mut m, Input::InGroup), []);
    assert_eq!(step(&mut m, Input::Gone(3)), [Output::Over(None)]);
    for _ in 0..2 * TRIES {
        assert_eq!(step(&mut unanswered, Input::AsksToJoin), []);
    }
    let out = step(&mut unanswered, Input::AsksToJoin);
    assert_eq!(out, [Output::Over(None)]);
}

/// A worker that joins through no address but its own starts a group: its
/// leave waits for no member.
#[test]
fn a_join_through_the_workers_own_address_holds_no_leave_up() {
    use crate::machines::{Core, Output as CoreOutput, calls::Calls, view};
    use noxerve_membership::{Config, Membership, Meta};
    use noxerve_placement::draw::{DrawKey, NodeDraws};

    let key = || DrawKey::derive(b"leave");
    let own = "quic://10.0.0.1:43100".to_string();
    for (join, waits) in [(own.clone(), false), ("quic://10.0.0.2:1".into(), true)] {
        let draws = NodeDraws::new(key(), 1, 1);
        let membership = Membership::new(1, own.clone(), Meta::new(), Config::default(), draws);
        let mut core = Core::new(Calls::new(key(), Default::default()), BTreeMap::new());
        core.view = Some(view::ViewMachine::new(membership, None));
        core.view(view::Input::Join(vec![join]), &mut Vec::new());
        let mut out = Vec::new();
        let start = Input::Start {
            maps: ["a".to_string()].into(),
            workers: Vec::new(),
            width: 1,
        };
        core.leave(start, &mut out);
        let over = out.contains(&CoreOutput::Leave(Output::Over(None)));
        assert_eq!(over, !waits);
    }
}

#[test]
fn the_leave_machine_obeys_the_laws_of_state_machines() {
    let mut x = 7u64;
    let mut inputs = vec![Input::Start {
        maps: ["a", "b"].map(String::from).into(),
        workers: vec![2, 3, 4],
        width: 2,
    }];
    inputs.extend((0..300).map(|_| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        let from = 2 + (x >> 61) % 4;
        let question = 1 + (x >> 40) % 24;
        match (x >> 44) % 18 {
            16 => Input::AsksToJoin,
            17 => Input::Joining(1),
            0 => answer(from, question, true),
            1 | 2 => answer(from, question, false),
            3 | 4 => Input::Lost(question),
            5 => Input::Gone(from),
            6 => Input::Leaves { from, question },
            7 => Input::Joined(from),
            _ => Input::Tick,
        }
    }));
    law::determinism(Leave::default, &inputs).unwrap();
    law::whole_state(Leave::default(), &inputs[..60]).unwrap();
}

/// A start that a later one passed asks nobody, whether it learns of that
/// before it leaves or while another worker is about to take its maps.
#[test]
fn a_start_that_was_passed_hands_nothing_over() {
    let (mut m, out) = start(&["a"], &[2], 1);
    let (_, [question]) = asked(&out, 2);
    assert_eq!(step(&mut m, Input::Passed), [Output::Over(None)]);
    assert_eq!(step(&mut m, answer(2, question, true)), []);
    assert_eq!(step(&mut m, Input::Joined(3)), []);

    let mut m = Leave::default();
    assert_eq!(step(&mut m, Input::Joining(2)), []);
    assert_eq!(step(&mut m, Input::Passed), []);
    let input = Input::Start {
        maps: BTreeSet::from(["a".to_string()]),
        workers: vec![2, 3],
        width: 2,
    };
    assert_eq!(step(&mut m, input), [Output::Over(None)]);
}

/// Two cores, worker 1 joining through worker 2, which started the group,
/// and the messages between them carried until none is left.
mod joined {
    use std::collections::{BTreeMap, VecDeque};

    use super::*;
    use crate::machines::{Core, Input as CoreInput, Output as CoreOutput, calls::Calls, view};
    use noxerve_membership::{Config, Membership, Meta};
    use noxerve_placement::draw::{DrawKey, NodeDraws};

    fn addr(id: WorkerId) -> String {
        format!("quic://10.0.0.{id}:43100")
    }

    fn core(id: WorkerId) -> Core {
        let key = || DrawKey::derive(b"leave");
        let draws = NodeDraws::new(key(), id, 1);
        let membership = Membership::new(id, addr(id), Meta::new(), Config::default(), draws);
        let mut core = Core::new(Calls::new(key(), Default::default()), BTreeMap::new());
        core.view = Some(view::ViewMachine::new(membership, None));
        core
    }

    /// Worker 2 has started the group; worker 1 has sent its join request,
    /// which is not answered yet.
    fn joining() -> (Core, Core, VecDeque<(WorkerId, CoreOutput)>) {
        let (mut founder, mut joiner) = (core(2), core(1));
        founder.step(
            CoreInput::View(view::Input::Join(vec![addr(2)])),
            &mut Vec::new(),
        );
        let mut out = Vec::new();
        joiner.step(CoreInput::View(view::Input::Join(vec![addr(2)])), &mut out);
        let queue = out.into_iter().map(|o| (1, o)).collect();
        (founder, joiner, queue)
    }

    /// Carries the membership messages in `queue`, and those they give,
    /// until none is left. Returns what the joiner's leave gave meanwhile.
    fn carry(
        founder: &mut Core,
        joiner: &mut Core,
        mut queue: VecDeque<(WorkerId, CoreOutput)>,
    ) -> Vec<Output> {
        let mut left = Vec::new();
        while let Some((from, o)) = queue.pop_front() {
            let (to, message) = match o {
                CoreOutput::View(view::Output::Send {
                    to,
                    addr: a,
                    via,
                    message,
                }) => {
                    let by_addr = a.map(|a| if a == addr(1) { 1 } else { 2 });
                    (to.or(by_addr).or(via), message)
                }
                CoreOutput::Leave(o) if from == 1 => {
                    left.push(o);
                    continue;
                }
                _ => continue,
            };
            let Some(to) = to else { continue };
            let core = if to == 1 { &mut *joiner } else { &mut *founder };
            let receive = view::Input::Receive {
                from,
                link: from,
                message,
            };
            let mut out = Vec::new();
            core.step(CoreInput::View(receive), &mut out);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
        left
    }

    fn maps() -> BTreeSet<String> {
        ["a".to_string()].into()
    }

    /// A list of members read before the join answer, and a leave started
    /// with it after the answer, asks nobody: the answer's member came in
    /// between. A leave started with the view as of its own step asks it.
    #[test]
    fn a_leave_asks_the_members_of_the_view_as_of_its_start() {
        let (mut founder, mut joiner, queue) = joining();
        let read: Vec<WorkerId> = Vec::new();
        carry(&mut founder, &mut joiner, queue);
        let start = Input::Start {
            maps: maps(),
            workers: read,
            width: 1,
        };
        let mut out = Vec::new();
        joiner.step(CoreInput::Leave(start), &mut out);
        assert_eq!(out, [CoreOutput::Leave(Output::Over(None))]);

        let (mut founder, mut joiner, queue) = joining();
        carry(&mut founder, &mut joiner, queue);
        let mut out = Vec::new();
        joiner.start_leave(maps(), 1, |others| others, &mut out);
        let asked: Vec<WorkerId> = (out.iter())
            .filter_map(|o| match o {
                CoreOutput::Leave(Output::Ask { to, .. }) => Some(*to),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [2]);
    }

    /// A leave that starts before the join answer waits for it, and asks
    /// the member that the answer brings in.
    #[test]
    fn a_member_that_joins_while_the_leave_runs_is_asked() {
        let (mut founder, mut joiner, queue) = joining();
        let mut out = Vec::new();
        joiner.start_leave(maps(), 1, |others| others, &mut out);
        assert!(
            !out.iter().any(|o| matches!(o, CoreOutput::Leave(_))),
            "{out:?}"
        );
        let left = carry(&mut founder, &mut joiner, queue);
        let asked: Vec<WorkerId> = (left.iter())
            .filter_map(|o| match o {
                Output::Ask { to, .. } => Some(*to),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [2]);
    }
}
