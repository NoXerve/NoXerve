//! An answer that is not complete is completed by a push.

use super::*;

fn pushes(out: &[Output]) -> Vec<WorkerId> {
    let pushed = |o: &Output| match o {
        Output::Push(asker) => Some(*asker),
        _ => None,
    };
    out.iter().filter_map(pushed).collect()
}

/// The asker does not ask again a worker whose answer was not complete,
/// on the pacer or otherwise, and takes its push. A link to it that
/// closes asks it again: the question it kept went over that link.
#[test]
fn an_answer_not_complete_waits_for_its_push() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), vec![2, 3]);
    m.step(answer(2, &[1, 2, 3], false), &mut Vec::new());
    // 3 says nothing: the pacer asks it again, and not 2.
    let mut out = Vec::new();
    for _ in 0..RESEND_TICKS {
        m.step(Input::Tick, &mut out);
    }
    assert_eq!(asks(&out), vec![3]);
    let mut out = Vec::new();
    m.step(Input::Closed(2), &mut out);
    assert_eq!(asks(&out), vec![2]);
    // The push completes the answer of 2.
    m.step(answer(2, &[1, 2, 3], true), &mut Vec::new());
    let mut out = Vec::new();
    for _ in 0..RESEND_TICKS {
        m.step(Input::Tick, &mut out);
    }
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
    m.step(
        Input::Incomplete {
            asker: 3,
            lost: false,
        },
        &mut out,
    );
    m.step(
        Input::Incomplete {
            asker: 4,
            lost: false,
        },
        &mut out,
    );
    m.step(
        Input::Incomplete {
            asker: 5,
            lost: true,
        },
        &mut out,
    );
    m.step(Input::Gone(4), &mut out);
    m.step(Input::Complete, &mut out);
    assert_eq!(pushes(&out), [], "it awaits newcomers");
    let mut out = Vec::new();
    m.step(Input::View(vec![2, 3, 5, 6]), &mut out);
    assert_eq!(pushes(&out), [3]);
    let mut out = Vec::new();
    m.step(Input::View(vec![2, 3, 5, 6, 7]), &mut out);
    assert_eq!(pushes(&out), [], "once");
}
