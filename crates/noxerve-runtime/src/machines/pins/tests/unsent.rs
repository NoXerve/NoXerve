//! A question that no link took goes again on an event, also on one that
//! came while it was on its way.

use super::*;

#[test]
fn a_question_no_link_took_goes_again_once_a_link_opens_or_the_view_changes() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), vec![2, 3]);
    for w in [2, 3] {
        m.step(Input::Unsent(w), &mut Vec::new());
    }
    // A link to another worker asks nobody.
    let mut out = Vec::new();
    m.step(Input::Linked(4), &mut out);
    assert_eq!(asks(&out), Vec::<WorkerId>::new());
    // A link to 2 asks 2 again, once.
    let mut out = Vec::new();
    m.step(Input::Linked(2), &mut out);
    assert_eq!(asks(&out), vec![2]);
    let mut out = Vec::new();
    m.step(Input::Linked(2), &mut out);
    assert_eq!(asks(&out), Vec::<WorkerId>::new());
    // A view asks 3, whose question no link took, once more.
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    assert_eq!(asks(&out).iter().filter(|&&w| w == 3).count(), 1);
    // One that answered is not asked again.
    m.step(answer(2, &[1, 2, 3], true), &mut Vec::new());
    m.step(Input::Unsent(2), &mut Vec::new());
    let mut out = Vec::new();
    m.step(Input::Linked(2), &mut out);
    assert_eq!(asks(&out), Vec::<WorkerId>::new());
}

/// An event that might give a way to a worker comes while the question to
/// it is on its way, and that question then turns out unsent. It goes
/// again at once, as no later event may come. One that no event overtook
/// waits for the next.
#[test]
fn an_event_that_overtook_an_unsent_question_asks_it_again() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), vec![2, 3]);
    // A relay frees a place while both questions are on their way, and a
    // link to 3 opens. Both were asked again by them, had they been
    // known to be unsent.
    m.step(Input::Freed, &mut Vec::new());
    for w in [2, 3] {
        let mut out = Vec::new();
        m.step(Input::Unsent(w), &mut out);
        assert_eq!(asks(&out), vec![w]);
    }
    // Those go, and nothing overtakes them, so they wait for the next event.
    for w in [2, 3] {
        let mut out = Vec::new();
        m.step(Input::Unsent(w), &mut out);
        assert_eq!(asks(&out), Vec::<WorkerId>::new());
    }
    let mut out = Vec::new();
    m.step(Input::Linked(3), &mut out);
    assert_eq!(asks(&out), vec![3]);
    // A link to 3 opens while that question is on its way.
    m.step(Input::Linked(3), &mut Vec::new());
    let mut out = Vec::new();
    m.step(Input::Unsent(3), &mut out);
    assert_eq!(asks(&out), vec![3]);
}
