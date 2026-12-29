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
