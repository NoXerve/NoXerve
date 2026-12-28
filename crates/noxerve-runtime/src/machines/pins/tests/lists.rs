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
