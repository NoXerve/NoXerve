//! An answer that is not complete is completed by a push.

use super::*;

/// The answer to the start `start` of `asker` was not complete.
fn incomplete(asker: WorkerId, start: Incarnation, lost: bool) -> Input {
    Input::Incomplete { asker, start, lost }
}

fn pushes(out: &[Output]) -> Vec<WorkerId> {
    let pushed = |o: &Output| match o {
        Output::Push(asker) => Some(*asker),
        _ => None,
    };
    out.iter().filter_map(pushed).collect()
}

/// The asker asks a worker again only on an event: not one whose answer
/// was not complete, which pushes the rest, nor one that has not answered
/// yet, until a link to it closes. The question it kept went over that
/// link.
#[test]
fn an_answer_not_complete_waits_for_its_push() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), vec![2, 3]);
    m.step(answer(2, &[1, 2, 3], false), &mut Vec::new());
    let mut out = Vec::new();
    for worker in [2, 3] {
        m.step(Input::Linked(worker), &mut out);
    }
    assert_eq!(asks(&out), Vec::<WorkerId>::new());
    let mut out = Vec::new();
    m.step(Input::Closed(2), &mut out);
    m.step(Input::Closed(3), &mut out);
    assert_eq!(asks(&out), vec![2, 3]);
    // The push completes the answer of 2: a link that closes then asks
    // only 3.
    m.step(answer(2, &[1, 2, 3], true), &mut Vec::new());
    let mut out = Vec::new();
    m.step(Input::Closed(2), &mut out);
    m.step(Input::Closed(3), &mut out);
    assert_eq!(asks(&out), vec![3]);
}

/// A worker whose answer was not complete pushes it once it can be: once
/// its first view is complete and the newcomer it waited for is in view,
/// once; not to an asker whose link closed, nor, while this worker has not
/// caught up after a loss, to one it said so.
#[test]
fn a_worker_pushes_an_answer_once_it_can_be_complete() {
    let mut m = Pins::new(2, 7);
    let mut out = Vec::new();
    for asker in [3, 4, 5, 6] {
        m.step(Input::Asked(asker), &mut out);
    }
    m.step(incomplete(3, 7, false), &mut out);
    m.step(incomplete(4, 7, false), &mut out);
    m.step(incomplete(5, 7, true), &mut out);
    m.step(Input::Gone(4), &mut out);
    m.step(Input::Complete, &mut out);
    assert_eq!(pushes(&out), Vec::<WorkerId>::new(), "it awaits newcomers");
    let mut out = Vec::new();
    m.step(Input::View(vec![2, 3, 5, 6]), &mut out);
    assert_eq!(pushes(&out), vec![3]);
    let mut out = Vec::new();
    m.step(Input::View(vec![2, 3, 5, 6, 7]), &mut out);
    assert_eq!(pushes(&out), Vec::<WorkerId>::new(), "once");
}

/// The news that an asker lost its state, in the very start that asked,
/// leaves the push owed to that start: nothing else asks again, as no link
/// of it closed. Only a push kept for an earlier start goes, as the start
/// that lost its state asks on links of its own.
#[test]
fn a_loss_of_the_start_that_asked_keeps_its_push() {
    let mut m = Pins::new(2, 7);
    let mut out = Vec::new();
    for asker in [3, 4] {
        m.step(Input::Asked(asker), &mut out);
        m.step(incomplete(asker, 5, false), &mut out);
    }
    m.step(Input::Lost(3, 5), &mut out);
    m.step(Input::Lost(4, 6), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(Input::View(vec![2, 3, 4]), &mut out);
    assert_eq!(pushes(&out), vec![3]);
}

/// A catch-up waits for a worker that left the view without a goodbye, as
/// one that is down, and lets it go once its goodbye comes, as a worker
/// says one only once it owes no catch-up an answer.
#[test]
fn a_catch_up_lets_go_of_a_worker_that_left_and_waits_for_one_that_is_down() {
    let seen = [1, 2, 3];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    m.step(catch_up(vec![], false), &mut out);
    m.step(answer(2, &seen, true), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(Input::Gone(3), &mut out);
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2]), &mut out);
    let learned = |out: &[Output]| out.iter().any(|o| matches!(o, Output::Learned(_)));
    assert!(!learned(&out), "{out:?}");
    assert_eq!(m.awaited(), [3]);
    let mut out = Vec::new();
    m.step(Input::Left(3), &mut out);
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
    assert!(m.awaited().is_empty());
}

/// What this worker posted to `asker`: its whole answer, or a part.
fn posted(asker: WorkerId, whole: bool) -> Input {
    let view = Pins::new(2, 7)
        .digests(asker, loss_tree_of([]).digest())
        .view;
    let fresh = false;
    Input::Answered {
        asker,
        view,
        fresh,
        whole,
    }
}

/// A question is owed from its arrival until its whole answer is posted:
/// while it is read, and once a push of it went, until that is posted, as
/// a leave says goodbye only once it owes none.
#[test]
fn a_question_is_owed_until_its_whole_answer_is_posted() {
    let mut m = Pins::new(2, 7);
    let mut out = Vec::new();
    m.step(Input::Asked(3), &mut out);
    assert_eq!(m.owed().reading, [3], "while it is read");
    m.step(posted(3, false), &mut out);
    m.step(incomplete(3, 7, false), &mut out);
    assert_eq!((m.owed().reading, m.owed().waits), (vec![], vec![3]));
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(Input::View(vec![2, 3]), &mut out);
    assert_eq!(pushes(&out), vec![3]);
    assert_eq!(m.owed().reading, [3], "once the push went");
    m.step(Input::Asked(3), &mut out);
    m.step(posted(3, true), &mut out);
    assert!(m.owed().reading.is_empty() && m.owed().waits.is_empty());
}

/// An answer in parts is owed until its last part is posted: the asker's
/// question for the next part follows each part before it. A link that
/// closes for good ends what is owed.
#[test]
fn an_answer_in_parts_is_owed_until_its_last_part() {
    let mut m = Pins::new(2, 7);
    let mut out = Vec::new();
    m.step(Input::Asked(3), &mut out);
    m.step(posted(3, false), &mut out);
    assert_eq!(m.owed().reading, [3], "between parts");
    m.step(Input::Asked(3), &mut out);
    m.step(posted(3, true), &mut out);
    assert!(m.owed().reading.is_empty());
    m.step(Input::Asked(4), &mut out);
    m.step(posted(4, false), &mut out);
    m.step(Input::Gone(4), &mut out);
    assert!(m.owed().reading.is_empty(), "its last link closed");
}

/// The sequence of seed 20817012 of five replicas, at the worker that
/// lost its state. The worker it waits for crashes and starts again, and
/// events ask the new start twice before either answer comes. It answers
/// both copies before its first view is complete, not complete, the first
/// by a view without worker 2 and the second, once 2 entered it, with
/// fewer pins, as it leaves out more. Its push names what follows the last
/// place of the second, as it goes on from the last answer it gave. The
/// last answer to a place counts, so the push completes it. The view of
/// the first copy is still a list it waits for, and as the worker keeps it
/// no more, it is asked once more, and the catch-up ends. Before, the first
/// answer counted, the push followed another place, and the catch-up waited
/// for ever.
#[test]
fn the_last_answer_to_a_place_counts_as_its_worker_goes_on_from_it() {
    let all = [1, 2, 3, 4];
    let keys = |n: u8| -> Vec<(Place, PinnedSet)> {
        (0..n)
            .map(|k| (at_key(&[k]), first(vec![1, 2, 4])))
            .collect()
    };
    let listed =
        |from, start, after: Option<u8>, pins, complete, seen: &[WorkerId]| Input::Listed {
            id: 7,
            from,
            start,
            after: after.map(|k| at_key(&[k])),
            pins,
            more: false,
            knows: knows(3, seen),
            complete,
            lost: false,
        };
    let mut m = Pins::new(3, 7);
    m.restore([1, 2, 4], true);
    let mut out = Vec::new();
    let lost = true;
    let (declares, members) = (true, all.to_vec());
    m.step(
        Input::CatchUp {
            declares,
            members,
            lost,
        },
        &mut out,
    );
    assert_eq!(asks(&out), [1, 2, 4]);
    m.step(Input::View(all.to_vec()), &mut Vec::new());
    m.step(listed(2, 20, None, keys(41), true, &all), &mut Vec::new());
    m.step(listed(1, 30, None, keys(41), true, &all), &mut Vec::new());
    assert_eq!(m.awaited(), [4]);
    // 4 crashes. Its last link closes, and the question finds no way.
    let mut out = Vec::new();
    m.step(Input::Gone(4), &mut out);
    m.step(Input::Unsent(4), &mut out);
    assert_eq!(asks(&out), [4]);
    // Its next start links, and is asked; a link of it closes while the
    // other is open, and it is asked again.
    let mut out = Vec::new();
    m.step(Input::Linked(4), &mut out);
    m.step(Input::Closed(4), &mut out);
    assert_eq!(asks(&out), [4, 4]);
    m.step(
        listed(4, 13, None, keys(41), false, &[1, 3, 4]),
        &mut Vec::new(),
    );
    m.step(listed(4, 13, None, keys(36), false, &all), &mut Vec::new());
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    assert!(asks(&out).is_empty(), "it waits for the push: {out:?}");
    // The push follows the last place of the last answer, and completes
    // it. The view of the first copy is fetched.
    let mut out = Vec::new();
    m.step(listed(4, 13, Some(35), vec![], true, &all), &mut out);
    assert_eq!(names(&out), [4], "the catch-up waits for ever: {out:?}");
    // The worker keeps that view no more, as the second copy began its
    // answer anew, so it is asked again, and its answer counts.
    let mut out = Vec::new();
    m.step(workers(&m, 4, &all), &mut out);
    assert_eq!(asks(&out), [4]);
    let mut out = Vec::new();
    m.step(listed(4, 13, None, keys(36), true, &all), &mut out);
    let [Output::Learned(learned)] = &out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(learned.len(), 41);
    assert!(m.awaited().is_empty());
}

/// The places of the questions to worker 2 in `out`, by the key of each.
fn asked_after(out: &[Output]) -> Vec<Option<u8>> {
    let after = |o: &Output| match o {
        Output::Ask { to: 2, after, .. } => Some(after.as_ref().map(|(_, k)| k[0])),
        _ => None,
    };
    out.iter().filter_map(after).collect()
}

/// A part of worker 2's answer to worker 1, of start `start`, after the
/// key `after`, with `keys`.
fn part(
    start: Incarnation,
    after: Option<u8>,
    keys: std::ops::Range<u8>,
    more: bool,
    complete: bool,
) -> Input {
    Input::Listed {
        id: 7,
        from: 2,
        start,
        after: after.map(|k| at_key(&[k])),
        pins: keys.map(|k| (at_key(&[k]), first(vec![2]))).collect(),
        more,
        knows: knows(1, &[1, 2]),
        complete,
        lost: false,
    }
}

/// Worker 1 catches up and asks worker 2, the only other.
fn asking_two() -> Pins {
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asked_after(&out), [None]);
    m
}

/// One link, whose answers come in the order they went. Two copies of the
/// first question are on their way. The answer to the first names 41 pins,
/// and an event asks for what follows its last place. The answer to the
/// second copy, by a view that grew, names 36 and starts the answer over.
/// So the answer to the later question, and its push, follow a place past
/// the last this worker has. Each is ignored and asks again for what
/// follows the place it has, and that answer counts. Before, both were
/// ignored, nothing was on its way, and the catch-up waited for ever.
#[test]
fn an_answer_past_the_place_this_worker_has_asks_again_from_it() {
    let mut m = asking_two();
    let mut out = Vec::new();
    m.step(Input::Closed(2), &mut out);
    assert_eq!(asked_after(&out), [None], "a second copy");
    m.step(part(1, None, 0..41, false, false), &mut Vec::new());
    let mut out = Vec::new();
    m.step(Input::Closed(2), &mut out);
    assert_eq!(asked_after(&out), [Some(40)]);
    m.step(part(1, None, 0..36, false, false), &mut Vec::new());
    for complete in [false, true] {
        let mut out = Vec::new();
        m.step(part(1, Some(40), 0..0, false, complete), &mut out);
        assert_eq!(asked_after(&out), [Some(35)], "the catch-up waits for ever");
    }
    let mut out = Vec::new();
    m.step(part(1, Some(35), 0..0, false, true), &mut out);
    let [Output::Learned(learned)] = &out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(learned.len(), 36);
}

/// A copy of a part that said `more` comes after the part after it was
/// asked. It names nothing new, and asks nothing more, as that question
/// is on its way.
#[test]
fn a_late_copy_of_a_part_asks_nothing_more() {
    let mut m = asking_two();
    let mut out = Vec::new();
    m.step(part(1, None, 0..2, true, false), &mut out);
    assert_eq!(asked_after(&out), [Some(1)]);
    let mut out = Vec::new();
    m.step(part(1, None, 0..2, true, false), &mut out);
    assert!(asked_after(&out).is_empty(), "it asked twice");
    let mut out = Vec::new();
    m.step(part(1, Some(1), 2..3, false, true), &mut out);
    let [Output::Learned(learned)] = &out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(learned.len(), 3);
}

/// An answer of an earlier start of worker 2 comes after one of its later
/// start. It counts for nothing, as the later start pushes its own.
#[test]
fn an_answer_of_an_earlier_start_counts_for_nothing() {
    let mut m = asking_two();
    m.step(part(5, None, 0..2, false, false), &mut Vec::new());
    let mut out = Vec::new();
    m.step(part(4, Some(1), 0..0, false, true), &mut out);
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(m.awaited(), [2]);
    let mut out = Vec::new();
    m.step(part(5, Some(1), 0..0, false, true), &mut out);
    assert!(matches!(&out[..], [Output::Learned(_)]), "{out:?}");
}
