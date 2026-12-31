//! A hold's voter that dropped its first pin, and its worker hearing every
//! worker again for that hold alone (docs/protocol.md, voter set, rule 7).

use super::*;

/// The drop gates the hold alone, on every other worker of the universe,
/// and asks those in the view. Of an answer in full, the hold's pin is
/// taken, and nothing else; the worker answered is heard again.
#[test]
fn a_drop_gates_its_hold_alone_until_each_worker_answers_again() {
    let seen = [1, 2, 3, 4];
    // Worker 4 is down, so the view holds three.
    let viewed = |mut input: Input| {
        if let Input::Listed { knows, .. } = &mut input {
            knows.view = tree_of([1, 2, 3]).digest();
        }
        input
    };
    let (h, r) = (hold("h"), register("r"));
    let mut m = Pins::new(1, 7);
    m.restore([2, 3, 4], false);
    m.restore_unheard(true, []);
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    out.clear();
    m.step(Input::Hear(h.clone()), &mut out);
    assert_eq!(asks(&out), [2, 3]);
    assert!(m.unheard().is_empty(), "a drop loses no other state");
    assert!(m.has_unheard([2], &h) && !m.has_unheard([2], &hold("g")));
    assert!(!m.has_unheard([2, 3, 4], &r));
    assert!(m.withholds(&[1, 2, 3], &h) && !m.withholds(&[1, 2, 3], &r));
    let pins = vec![
        (at_hold(), first(vec![1, 2, 3])),
        (at_key(b"k"), first(vec![2, 3, 4])),
    ];
    out.clear();
    m.step(viewed(named(2, &seen, pins)), &mut out);
    let told = out.iter().find_map(|o| match o {
        Output::Told { from: 2, pins } => Some(pins.keys().cloned().collect::<Vec<_>>()),
        _ => None,
    });
    assert_eq!(told, Some(vec![at_hold()]), "{out:?}");
    m.step(Input::Took(2), &mut out);
    assert_eq!(out.last(), Some(&Output::Unheard(vec![])));
    assert!(!m.has_unheard([2], &h) && m.has_unheard([3], &h));
    assert_eq!(m.unheard_for(&h).collect::<Vec<_>>(), [3, 4]);
}
