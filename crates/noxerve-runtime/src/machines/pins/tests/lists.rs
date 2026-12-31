//! The lists of workers an answer gives the digests of, as digest trees.

use super::*;

/// Each digest a worker gives, and each it holds its own lists by, is that
/// of the list as it is, after every change: the universe, the view with
/// the asker, the workers asked with itself, and the losses.
#[test]
fn each_list_digest_is_that_of_its_workers() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    for view in [vec![1, 2, 3], vec![1, 3, 4], vec![1, 4], vec![1, 2, 5]] {
        m.step(Input::View(view.clone()), &mut out);
        m.step(Input::Seen(view.clone()), &mut out);
        let knows = m.digests(6, loss_tree_of([]).digest());
        let with_asker = tree_of(view.iter().copied().chain([6]));
        assert_eq!(knows.view, with_asker.digest(), "view {view:?}");
        assert_eq!(knows.universe, tree_of(m.universe()).digest());
        assert_eq!(m.own_digest(List::Universe), knows.universe);
    }
    let mut j = Pins::new(1, 7);
    j.restore([2], true);
    j.step(Input::Complete, &mut out);
    out.clear();
    j.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), [2]);
    assert_eq!(j.own_digest(List::View), tree_of([1, 2]).digest());
    j.step(answer(2, &[2, 3], true), &mut out);
    j.step(workers(&j, 2, &[2, 3]), &mut out);
    assert_eq!(j.own_digest(List::View), tree_of([1, 2, 3]).digest());
    for (worker, start) in [(4, 2), (5, 1), (4, 3)] {
        m.step(Input::Lost(worker, start), &mut out);
    }
    let losses = loss_tree_of([(4, 3), (5, 1)]);
    assert_eq!(m.own_digest(List::Losses), losses.digest());
}

/// A reply of lists ends the question it answers, also once the answer
/// that asked was let go, as when a worker that lost its state asks
/// everyone again: the list it brings counts for the answer given again,
/// and the workers in it are asked. Dropped, the question would stay open,
/// and the answer given again would wait on it for ever.
#[test]
fn a_reply_for_an_answer_let_go_counts() {
    let seen = [1, 2, 3, 4];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], true), &mut out);
    out.clear();
    m.step(answer(2, &seen, true), &mut out);
    assert_eq!(names(&out), [2]);
    // Worker 3 lost its state too: worker 1 asks everyone again, and lets
    // worker 2's answer go.
    m.step(lost_too(3, &[1, 2, 3]), &mut out);
    assert!(asks(&out).contains(&2), "{out:?}");
    out.clear();
    m.step(workers(&m, 2, &seen), &mut out);
    assert_eq!(asks(&out), [4]);
}

/// A worker that answered keeps the view its answer named for the asker's
/// fetch, so a view that grew after the answer is not another one: the
/// asker learns the view the pins were picked by, asks the workers in it,
/// and does not ask again for the pins. Served from the view as it is by
/// then, the fetch would find a view that changed, and the asker would
/// let the answer go and ask for it again.
#[test]
fn a_fetch_after_the_answerer_s_view_grew_takes_the_view_answered_by() {
    let mut a = Pins::new(2, 7);
    let mut out = Vec::new();
    a.step(Input::View(vec![2, 3, 4]), &mut out);
    let knows = a.digests(1, loss_tree_of([]).digest());
    let view = knows.view;
    let fresh = true;
    a.step(
        Input::Answered {
            asker: 1,
            view,
            fresh,
            whole: true,
        },
        &mut out,
    );
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    m.step(Input::View(vec![1, 2]), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![2], false), &mut out);
    out.clear();
    let answer = Input::Listed {
        id: 7,
        from: 2,
        start: 1,
        after: None,
        pins: vec![],
        more: false,
        knows,
        complete: true,
        lost: false,
    };
    m.step(answer, &mut out);
    assert_eq!(names(&out), [2]);
    // Worker 5 joins worker 2's view before the fetch comes.
    a.step(Input::View(vec![2, 3, 4, 5]), &mut out);
    out.clear();
    let (universe, view, _) = m.lists_asked(2);
    let reply = Input::Workers {
        id: 7,
        from: 2,
        universe: universe.map(|u| a.ranges(List::Universe, 1, &u)),
        view: view.map(|v| a.ranges(List::View, 1, &v)),
        losses: None,
    };
    m.step(reply, &mut out);
    let asked = asks(&out);
    assert!(!asked.contains(&2), "asked again: {out:?}");
    assert!(asked.contains(&3) && asked.contains(&4), "{out:?}");
}
