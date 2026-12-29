use noxerve_machine::run;
use noxerve_replication::tree::Prefix;

use super::*;

mod hear;
mod lists;
mod push;

fn hold(name: &str) -> Object {
    Object::Hold(name.to_string())
}

fn register(name: &str) -> Object {
    Object::Register(name.to_string())
}

/// The asks of worker 1, which catches up.
fn catch_up(members: Vec<WorkerId>, lost: bool) -> Input {
    Input::CatchUp {
        declares: true,
        members,
        lost,
    }
}

/// What a worker that knows `seen`, all of them in its view, says of that
/// to worker `asker`.
fn knows(asker: WorkerId, seen: &[WorkerId]) -> Digests {
    let mut other = Pins::new(seen[0], 7);
    other.step(Input::View(seen.to_vec()), &mut Vec::new());
    other.digests(asker, loss_tree_of([]).digest())
}

/// Worker `from`'s answer to worker 1, which knows `seen`, and names
/// `pins`.
fn named(from: WorkerId, seen: &[WorkerId], pins: Vec<(Place, PinnedSet)>) -> Input {
    Input::Listed {
        id: 7,
        from,
        start: 1,
        after: None,
        pins,
        more: false,
        knows: knows(1, seen),
        complete: true,
        lost: false,
    }
}

/// An answer that names no pin.
fn answer(from: WorkerId, seen: &[WorkerId], complete: bool) -> Input {
    let mut answer = named(from, seen, vec![]);
    if let Input::Listed { complete: c, .. } = &mut answer {
        *c = complete;
    }
    answer
}

/// An answer that says its worker lost its state too.
fn lost_too(from: WorkerId, seen: &[WorkerId]) -> Input {
    let mut answer = answer(from, seen, false);
    if let Input::Listed { lost, .. } = &mut answer {
        *lost = true;
    }
    answer
}

/// Worker `from`, which knows `seen`, all of them in its view, names to
/// worker 1 what `universe` and `view` ask of those lists.
fn reply(from: WorkerId, seen: &[WorkerId], universe: Option<Asked>, view: Option<Asked>) -> Input {
    let mut other = Pins::new(seen[0], 7);
    other.step(Input::View(seen.to_vec()), &mut Vec::new());
    Input::Workers {
        id: 7,
        from,
        universe: universe.map(|a| other.ranges(List::Universe, 1, &a)),
        view: view.map(|a| other.ranges(List::View, 1, &a)),
        losses: None,
    }
}

/// Worker `from`, which knows `seen`, all of them in its view, names to
/// worker 1, `m`, the workers it was asked about.
fn workers(m: &Pins, from: WorkerId, seen: &[WorkerId]) -> Input {
    let (universe, view, _) = m.lists_asked(from);
    reply(from, seen, universe, view)
}

/// The same, about the whole of the lists that `from`'s answer gave the
/// digests of, asked or not.
fn workers_whole(from: WorkerId, seen: &[WorkerId]) -> Input {
    let k = knows(1, seen);
    let all = |of| {
        Some(Asked {
            of,
            ranges: vec![Prefix::ALL],
        })
    };
    reply(from, seen, all(k.universe), all(k.view))
}

/// Where the pin of hold `h` is, and that of key `k` of register `r`.
fn at_hold() -> Place {
    (hold("h"), Vec::new())
}

fn at_key(key: &[u8]) -> Place {
    (register("r"), key.to_vec())
}

/// The workers asked whom they know.
fn names(out: &[Output]) -> Vec<WorkerId> {
    out.iter()
        .filter_map(|o| match o {
            Output::AskWorkers { to, .. } => Some(*to),
            _ => None,
        })
        .collect()
}

/// The workers asked for their pins.
fn asks(out: &[Output]) -> Vec<WorkerId> {
    out.iter()
        .filter_map(|o| match o {
            Output::Ask { to, .. } => Some(*to),
            _ => None,
        })
        .collect()
}

/// The set a joiner takes for an object, of those named for it.
#[test]
fn a_joiner_takes_the_set_a_majority_of_its_members_named() {
    let mut m = Pins::new(2, 7);
    m.restore([], true);
    let mut out = Vec::new();
    let members = vec![1, 2, 3, 4];
    m.step(catch_up(vec![1, 3, 4], false), &mut out);
    for from in [1, 3, 4] {
        m.step(
            Input::Listed {
                id: 7,
                from,
                start: 1,
                after: None,
                pins: vec![],
                more: false,
                knows: knows(2, &members),
                complete: true,
                lost: false,
            },
            &mut out,
        );
    }
    let set = |named: &[(WorkerId, PinnedSet)]| m.set_of(named).map(|p| p.set);
    // Worker 3 pinned a wider set by its own vote alone.
    let wide = first(vec![1, 2, 3]);
    assert_eq!(
        set(&[(1, first(vec![1])), (3, wide.clone())]),
        Some(vec![1])
    );
    // With this worker's vote alone, it would have a majority: it is
    // not in use.
    assert_eq!(set(&[(3, wide.clone())]), None);
    // Worker 1 only learned of the set that worker 3 pinned alone.
    let learned = PinnedSet {
        pinned: false,
        ..wide.clone()
    };
    assert_eq!(set(&[(1, learned), (3, wide.clone())]), None);
    // Worker 9, a member, is down: the set may be in use.
    assert_eq!(set(&[(3, first(vec![3, 4, 9]))]), Some(vec![3, 4, 9]));
    // Worker 4 answered that it has no pin: nobody used the set yet.
    assert_eq!(set(&[(3, first(vec![1, 3, 4]))]), None);
    // After a move, the new set is the wider one; a growth's is newest.
    assert_eq!(
        set(&[
            (1, first(vec![1])),
            (1, first(vec![1, 3, 4])),
            (3, first(vec![1, 3, 4]))
        ]),
        Some(vec![1, 3, 4])
    );
    assert_eq!(
        set(&[(1, first(vec![1])), (3, grown(vec![1, 2, 3]))]),
        Some(vec![1, 2, 3])
    );
}

/// Two workers that lost their state do not wait for each other, and
/// each asks the other again once it caught up itself. One that joins
/// waits for both: it can learn of them what nobody else names.
#[test]
fn two_workers_that_lost_their_state_do_not_wait_for_each_other() {
    let seen = [1, 2, 3];
    for lost in [true, false] {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3], true);
        let mut out = Vec::new();
        m.step(catch_up(vec![2, 3], lost), &mut out);
        m.step(Input::View(vec![1, 3]), &mut out);
        m.step(Input::Complete, &mut out);
        m.step(answer(3, &seen, true), &mut out);
        out.clear();
        m.step(lost_too(2, &seen), &mut out);
        if lost {
            // Worker 3 may have left out what worker 2 was to name.
            assert_eq!(asks(&out), [3]);
            let asked = |o: &Output| matches!(o, Output::Ask { all: true, .. });
            assert!(out.iter().all(asked), "{out:?}");
            out.clear();
            m.step(answer(3, &seen, true), &mut out);
        }
        assert_eq!(matches!(out.first(), Some(Output::Learned(_))), lost);
        assert_eq!(m.unheard(), if lost { vec![2] } else { vec![] });
        if !lost {
            continue;
        }
        m.step(Input::Stored, &mut out);
        out.clear();
        m.step(Input::View(vec![1, 2, 3]), &mut out);
        let all = matches!(
            out[..],
            [Output::Ask {
                to: 2,
                all: true,
                ..
            }]
        );
        assert!(all, "{out:?}");
        out.clear();
        m.step(lost_too(2, &seen), &mut out);
        assert_eq!(out, []);
        m.step(answer(2, &seen, true), &mut out);
        assert!(matches!(out[..], [Output::Told { from: 2, .. }]), "{out:?}");
    }
}

/// A worker that answered, left a pin out that a worker without its state
/// was to name, and then left for good, is not heard: the pin may be one
/// that this worker held.
#[test]
fn one_that_left_a_pin_out_for_a_worker_without_it_is_not_heard() {
    let seen = [1, 2, 3];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![2, 3], true), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(answer(3, &seen, true), &mut out);
    m.step(Input::Gone(3), &mut out);
    m.step(lost_too(2, &seen), &mut out);
    assert!(matches!(out.last(), Some(Output::Learned(_))), "{out:?}");
    assert_eq!(m.unheard(), [2, 3]);
}

/// A pin is left out only by a worker outside its set, and only if so many
/// of the set are in its view that one of them is in every quorum.
#[test]
fn a_pin_is_left_out_if_every_quorum_of_its_set_is_asked() {
    let out = |me, set: &[WorkerId], sealed: &[WorkerId], view: &[WorkerId]| {
        leaves_out(me, set, sealed, |w| view.contains(&w))
    };
    assert!(!out(1, &[1], &[], &[1, 2, 3]));
    assert!(!out(4, &[1], &[1, 2, 4], &[1, 2, 3]));
    for size in 1..=7 {
        let set: Vec<WorkerId> = (1..=size).collect();
        let quorum = size / 2 + 1;
        for there in 0..=size {
            // Those that are not in view may be a quorum.
            let hidden = size - there >= quorum;
            assert_eq!(out(9, &set, &[], &set[..there as usize]), !hidden);
        }
    }
}

/// A worker that lost its state withholds each first set whose quorum
/// it may have made with workers it has not heard since, also after a
/// start with state, until each named its pins and they are stored.
#[test]
fn a_worker_that_lost_its_state_withholds_the_sets_of_those_it_has_not_heard() {
    let seen = [1, 2, 3, 4];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3, 4], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![2], true), &mut out);
    m.step(Input::Complete, &mut out);
    let mut alone = answer(2, &seen, true);
    if let Input::Listed { knows, .. } = &mut alone {
        // Its view holds no other worker: nobody else is asked.
        knows.view = tree_of([1, 2]).digest();
    }
    m.step(alone, &mut out);
    m.step(Input::Stored, &mut out);
    let mut again = Pins::new(1, 7);
    again.restore(m.universe(), false);
    again.restore_unheard(true, m.unheard());
    for mut m in [m, again] {
        assert_eq!(m.unheard(), [3, 4]);
        assert!(m.withholds(&[1, 2, 3], &register("r")) && m.withholds(&[1, 3], &register("r")));
        assert!(
            m.withholds(&[1, 2, 3, 4, 5], &register("r"))
                && !m.withholds(&[1, 2, 3, 5, 6], &register("r"))
        );
        assert!(!m.withholds(&[1, 2], &register("r")) && !m.withholds(&[1], &register("r")));
        let mut out = Vec::new();
        m.step(Input::View(vec![1, 2, 3]), &mut out);
        assert_eq!(asks(&out), [3]);
        m.step(answer(3, &seen, true), &mut out);
        assert!(m.withholds(&[1, 2, 3], &register("r")));
        m.step(Input::Took(3), &mut out);
        assert_eq!(out.last(), Some(&Output::Unheard(vec![4])));
        assert!(
            !m.withholds(&[1, 2, 3], &register("r")) && m.withholds(&[1, 2, 4], &register("r"))
        );
    }
}

/// A worker that catches up asks everyone in the view of one that
/// answered in full, and counts no answer that is not complete.
#[test]
fn a_worker_that_catches_up_asks_everyone_it_hears_of() {
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), [2]);
    out.clear();
    m.step(answer(2, &[2, 3], false), &mut out);
    assert_eq!(out, []);
    m.step(answer(2, &[2, 3], true), &mut out);
    assert_eq!(names(&out), [2]);
    m.step(workers(&m, 2, &[2, 3]), &mut out);
    assert_eq!(asks(&out), [3]);
    assert_eq!(m.universe(), [1, 2, 3]);
    out.clear();
    m.step(answer(3, &[2, 3], true), &mut out);
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
}

/// Of the workers that give one digest, one is asked for the list, and the
/// others count once it came. If the one asked is gone, or knows others by
/// then, another is asked.
#[test]
fn a_list_of_workers_is_asked_of_one_worker() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3, 4, 5], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    m.step(Input::Complete, &mut out);
    out.clear();
    let seen = [2, 3, 4, 5, 6];
    for from in [2, 3, 4] {
        m.step(answer(from, &seen, true), &mut out);
    }
    assert_eq!(names(&out), [2]);
    out.clear();
    m.step(Input::Gone(2), &mut out);
    assert_eq!(names(&out), [3]);
    out.clear();
    m.step(workers(&m, 3, &[2, 3, 4, 5, 6, 7]), &mut out);
    // Worker 3 knows more by now. Its universe only grows, so the fetch
    // goes on from it at what it is now; it picked its pins by another
    // view, so it is asked for them again, and the view the others gave
    // is fetched from worker 4.
    assert_eq!(names(&out), [3, 4]);
    assert_eq!(asks(&out), [3]);
    out.clear();
    m.step(workers(&m, 3, &[2, 3, 4, 5, 6, 7]), &mut out);
    assert_eq!(m.universe(), [1, 2, 3, 4, 5, 6, 7]);
    out.clear();
    m.step(workers(&m, 4, &seen), &mut out);
    // Worker 6 is in the view the others gave.
    assert_eq!(asks(&out), [6]);
    out.clear();
    for from in [3, 5, 6, 7] {
        m.step(answer(from, &seen, true), &mut out);
    }
    assert_eq!(out, [], "worker 2 is asked again");
    m.step(answer(2, &seen, true), &mut out);
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
}

/// An answer waits for every list whose digest one of its parts gave and
/// that this worker lacks: the view each part was picked by, the universe
/// and the losses. They are asked for at once, and again by the pacer.
#[test]
fn an_answer_waits_for_every_list_it_names() {
    let mut other = Pins::new(2, 7);
    other.step(Input::View(vec![2, 5]), &mut Vec::new());
    let before = other.digests(1, loss_tree_of([]).digest());
    other.step(Input::View(vec![2]), &mut Vec::new());
    let part = |after: Option<&[u8]>, key: &[u8], more, knows| Input::Listed {
        id: 7,
        from: 2,
        start: 1,
        after: after.map(at_key),
        pins: vec![(at_key(key), first(vec![2]))],
        more,
        knows,
        complete: !more,
        lost: false,
    };
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    m.step(part(None, b"a", true, before), &mut out);
    out.clear();
    let now = other.digests(1, loss_tree_of([(9, 1)]).digest());
    m.step(part(Some(b"a"), b"b", false, now), &mut out);
    let lists = out.clone();
    let asks_all = |o: &Output| {
        matches!(o, Output::AskWorkers { id: 7, to: 2, universe: Some(u), view: Some(v), losses: Some(l) }
            if [u, v, l].iter().all(|a| a.ranges == [Prefix::ALL]))
    };
    assert!(lists.len() == 1 && asks_all(&lists[0]), "{lists:?}");
    out.clear();
    m.step(Input::Closed(2), &mut out);
    assert_eq!(out, lists, "the question may be lost with the link");
}

/// A worker that asks everyone for all pins counts none of the answers it
/// has, also not one that only waits for a list: they may leave a pin out.
#[test]
fn an_answer_that_may_leave_a_pin_out_goes_once_all_are_asked_for() {
    let seen = [1, 2, 3, 4];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], true), &mut out);
    m.step(answer(2, &seen, true), &mut out);
    assert_eq!(names(&out), [2]);
    out.clear();
    m.step(lost_too(3, &seen), &mut out);
    let all = |o: &Output| {
        matches!(
            o,
            Output::Ask {
                to: 2,
                all: true,
                ..
            }
        )
    };
    assert!(out.iter().any(all), "{out:?}");
    m.step(workers(&m, 2, &seen), &mut out);
    assert!(m.asks(2), "its first answer counts");
}

/// A worker whose links closed names its pins again, and each counts once.
#[test]
fn a_pin_named_again_counts_once() {
    let seen = [1, 2, 3, 4];
    let pin = || vec![(at_key(b"k"), first(vec![2, 3, 4]))];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3, 4], true);
    let mut out = Vec::new();
    m.step(Input::View(seen.to_vec()), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    m.step(named(2, &seen, pin()), &mut out);
    m.step(Input::Gone(2), &mut out);
    m.step(named(2, &seen, pin()), &mut out);
    out.clear();
    for from in [3, 4] {
        m.step(answer(from, &seen, true), &mut out);
    }
    // One of three is pinned to the set: it is in use nowhere.
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
}

/// Workers 3 and 4 pinned a set of five, and worker 2 may have been the
/// third. It lost its state, was told of that set and of one that worker 5
/// took alone, and cannot tell: a joiner counts it for both, and knows the
/// set that may be in use. If it named one as if it were sure, the joiner
/// would drop the other.
#[test]
fn a_worker_that_cannot_tell_its_set_counts_for_each_it_was_told_of() {
    let seen = [1, 2, 3, 4, 5, 6, 7];
    let (used, stray) = (vec![2, 3, 4, 5, 6], vec![2, 3, 5, 6, 7]);
    let learns = |two: PinnedSet| {
        let mut m = Pins::new(1, 7);
        m.restore([2, 3, 4, 5, 6, 7], true);
        let mut out = Vec::new();
        m.step(Input::View(seen.to_vec()), &mut out);
        m.step(Input::Complete, &mut out);
        m.step(catch_up(vec![], false), &mut out);
        let of = |from, pin| named(from, &seen, vec![(at_key(b"k"), pin)]);
        for (from, pin) in [
            (2, two),
            (3, first(used.clone())),
            (4, first(used.clone())),
            (5, first(stray.clone())),
        ] {
            m.step(of(from, pin), &mut out);
        }
        out.clear();
        for from in [6, 7] {
            m.step(answer(from, &seen, true), &mut out);
        }
        let Some(Output::Learned(learned)) = out.pop() else {
            panic!("{out:?}");
        };
        learned.into_values().next().map(|l| l.pin.set)
    };
    let unsure = PinnedSet::told(stray.clone(), Some(vec![used.clone()]));
    assert_eq!(learns(unsure), Some(used.clone()));
    assert_eq!(learns(first(stray.clone())), None);
}

/// Worker 2 answered, and then lost its state. Worker 3 says so: worker 2 is
/// asked again, an answer from before the loss counts no more, and the
/// new start is waited for.
#[test]
fn an_answer_from_before_a_loss_does_not_count() {
    let seen = [1, 2, 3];
    let of = |start| {
        let mut of_start = answer(2, &seen, true);
        if let Input::Listed { start: s, .. } = &mut of_start {
            *s = start;
        }
        of_start
    };
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(Input::View(seen.to_vec()), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    m.step(of(1), &mut out);
    assert!(!m.asks(2));
    out.clear();
    m.step(Input::Lost(2, 5), &mut out);
    assert_eq!(asks(&out), [2]);
    out.clear();
    // Those that answer now know of the loss.
    let knowing = |mut answer: Input| {
        if let Input::Listed { knows, .. } = &mut answer {
            knows.losses = loss_tree_of([(2, 5)]).digest();
        }
        answer
    };
    m.step(knowing(answer(3, &seen, true)), &mut out);
    m.step(of(1), &mut out);
    assert!(m.asks(2) && out.is_empty(), "{out:?}");
    m.step(knowing(of(5)), &mut out);
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
    // Heard of after it answered, the loss changes nothing.
    let mut m2 = Pins::new(1, 7);
    m2.restore([2, 3], true);
    m2.step(Input::View(seen.to_vec()), &mut out);
    m2.step(catch_up(vec![], false), &mut out);
    m2.step(of(5), &mut out);
    m2.step(Input::Lost(2, 5), &mut out);
    assert!(!m2.asks(2));
}

/// The voters a worker names are seen: one that comes back without its
/// state is known by them.
#[test]
fn the_voters_of_a_named_set_are_seen() {
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![], false), &mut out);
    let pins = vec![(at_hold(), first(vec![2, 8, 9]))];
    m.step(named(2, &[1, 2], pins), &mut out);
    assert_eq!(m.universe(), [1, 2, 8, 9]);
}

/// A list of pins in parts: each is asked for after the last place of the
/// one before, counts once, and counts only with the last one. An answer
/// that is not complete keeps its place; that of a worker that lost its
/// state, or whose links closed, starts over.
#[test]
fn a_list_of_pins_comes_in_parts() {
    let part = |after: Option<&[u8]>, keys: &[&[u8]], more, complete, lost| Input::Listed {
        id: 7,
        from: 2,
        start: 1,
        after: after.map(at_key),
        pins: (keys.iter().map(|k| (at_key(k), first(vec![2])))).collect(),
        more,
        knows: knows(1, &[1, 2]),
        complete,
        lost,
    };
    let next = |out: &mut Vec<Output>| match &std::mem::take(out)[..] {
        [] => None,
        [Output::Ask { to: 2, after, .. }] => Some(after.clone().map(|(_, k)| k)),
        out => panic!("{out:?}"),
    };
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(Input::Complete, &mut out);
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(next(&mut out), Some(None));
    m.step(part(None, &[b"a", b"b"], true, false, false), &mut out);
    assert_eq!(next(&mut out), Some(Some(b"b".to_vec())));
    m.step(part(None, &[b"a", b"b"], true, false, false), &mut out);
    assert_eq!(next(&mut out), None, "it came twice");
    m.step(part(Some(b"b"), &[b"c"], false, false, false), &mut out);
    assert_eq!(next(&mut out), None, "asked again by the pacer");
    m.step(part(Some(b"c"), &[], false, false, true), &mut out);
    assert_eq!(next(&mut out), None, "its answer comes as a push");
    m.step(part(None, &[b"a"], true, false, false), &mut out);
    assert_eq!(next(&mut out), Some(Some(b"a".to_vec())));
    m.step(Input::Gone(2), &mut out);
    m.step(part(Some(b"a"), &[b"b"], false, true, false), &mut out);
    assert_eq!(next(&mut out), None, "the part before went with its link");
    m.step(part(None, &[b"a", b"b"], true, false, false), &mut out);
    out.clear();
    m.step(part(Some(b"b"), &[b"c"], false, true, false), &mut out);
    let [Output::Learned(learned)] = &out[..] else {
        panic!("{out:?}");
    };
    let keys: Vec<_> = learned.keys().map(|(_, k)| k.as_slice()).collect();
    assert_eq!(keys, [b"a", b"b", b"c"]);
}

/// An answer whose link closed is asked for again, unless its worker
/// left the view for good; one a worker never gave is waited for.
#[test]
fn a_link_that_closes_takes_its_answer_back() {
    let seen = [1, 2, 3];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    m.step(catch_up(vec![], false), &mut out);
    m.step(answer(2, &seen, true), &mut out);
    m.step(Input::Gone(2), &mut out);
    m.step(answer(3, &seen, true), &mut out);
    out.clear();
    m.step(Input::Complete, &mut out);
    assert_eq!(out, [], "worker 2's answer is taken back");
    m.step(Input::View(vec![1, 3]), &mut out);
    assert_eq!(out, [Output::Learned(BTreeMap::new())]);
}

/// An answer waits for a newcomer until it enters the view or its
/// links close.
#[test]
fn an_answer_waits_for_a_newcomer_until_it_is_in_view_or_gone() {
    let mut m = Pins::new(1, 7);
    let mut out = Vec::new();
    m.step(Input::Asked(2), &mut out);
    assert!(!m.awaits_newcomer(2) && m.awaits_newcomer(3));
    m.step(Input::View(vec![1, 2]), &mut out);
    assert!(!m.awaits_newcomer(3));
    m.step(Input::Asked(4), &mut out);
    assert!(m.awaits_newcomer(3));
    m.step(Input::Gone(4), &mut out);
    assert!(!m.awaits_newcomer(3));
    assert_eq!(m.universe(), [1, 2, 4]);
}

#[test]
fn a_worker_with_state_settles_when_its_first_view_is_complete() {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], false);
    let trace = run(&mut m, [Input::Seen(vec![1, 2]), Input::Complete]);
    assert_eq!(trace, vec![vec![], vec![Output::Settled]]);
    // A worker seen after that grows the universe.
    let trace = run(&mut m, [Input::Seen(vec![4])]);
    assert_eq!(trace, vec![vec![Output::Store(vec![4]), Output::Grown]]);
}

#[test]
fn a_worker_that_catches_up_settles_once_every_worker_answered_and_it_stored() {
    let seen = [1, 2, 3];
    let mut m = Pins::new(1, 7);
    m.restore([], true);
    let mut out = Vec::new();
    m.step(Input::Seen(vec![2, 3]), &mut out);
    m.step(Input::Complete, &mut out);
    assert!(!m.is_settled() && m.is_catching_up());
    out.clear();
    m.step(catch_up(vec![], false), &mut out);
    assert_eq!(asks(&out), [2, 3]);
    let of_two = vec![(at_key(b"k"), first(vec![2])), (at_hold(), first(vec![2]))];
    let of_three = vec![(at_key(b"k"), grown(vec![2, 3]))];
    let mut another = named(3, &seen, of_two.clone());
    if let Input::Listed { id, .. } = &mut another {
        *id = 6;
    }
    let trace = run(
        &mut m,
        [
            // A worker that lost its state lists nothing it can vouch for:
            // asked again.
            lost_too(2, &seen),
            named(2, &seen, of_two),
            // Another listing's answer counts for nothing.
            another,
            named(3, &seen, of_three),
        ],
    );
    let learned = BTreeMap::from([(
        ("r".to_string(), b"k".to_vec()),
        Learned::new(grown(vec![2, 3]), &[], false),
    )]);
    let nothing = Vec::new;
    assert_eq!(
        trace,
        vec![
            nothing(),
            nothing(),
            nothing(),
            vec![Output::Learned(learned)]
        ]
    );
    assert_eq!(m.named("h"), &[(2, first(vec![2]))]);
    assert!(!m.is_settled());
    assert_eq!(run(&mut m, [Input::Stored]), vec![vec![Output::Settled]]);
    assert!(!m.is_catching_up());
}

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

fn first(set: Vec<WorkerId>) -> PinnedSet {
    PinnedSet::first(set)
}

/// `set`, grown from its first member.
fn grown(set: Vec<WorkerId>) -> PinnedSet {
    PinnedSet {
        from: vec![set[0]],
        ..PinnedSet::first(set)
    }
}

/// Inputs drawn from `seed` by a fixed rule.
fn inputs(seed: u64, n: usize) -> Vec<Input> {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut next = move |m: u64| {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (x >> 33) % m
    };
    (0..n)
        .map(|_| match next(17) {
            0 => Input::Seen(vec![next(5) + 1, next(5) + 1]),
            7 => Input::View(vec![1, next(5) + 1]),
            1 => Input::Complete,
            2 => Input::CatchUp {
                declares: next(8) > 0,
                members: vec![1; next(2) as usize],
                lost: next(2) == 1,
            },
            8 => Input::Asked(next(5) + 1),
            9 => Input::Gone(next(5) + 1),
            12 => Input::Left(next(5) + 1),
            13 => Input::Freed,
            3 => Input::Closed(next(5) + 1),
            10 => Input::Took(next(5) + 1),
            11 => Input::Lost(next(5) + 1, 1 + next(3)),
            4 => Input::Stored,
            _ => {
                let from = next(5) + 1;
                let seen: Vec<_> = (1..=1 + next(4)).collect();
                if next(4) == 0 {
                    return workers_whole(from, &seen);
                }
                let set = PinnedSet {
                    set: (1..=next(4)).collect(),
                    from: vec![1; next(2) as usize],
                    pinned: next(2) == 1,
                    sealed: vec![1; next(2) as usize],
                    ..PinnedSet::default()
                };
                let at = [at_key(&[next(2) as u8]), at_hold()];
                Input::Listed {
                    id: 6 + next(2),
                    from,
                    start: 1 + next(2),
                    after: (next(3) == 0).then(|| at_key(&[next(2) as u8])),
                    pins: vec![(at[next(2) as usize].clone(), set)],
                    more: next(3) == 0,
                    knows: knows(1, &seen),
                    complete: next(3) > 0,
                    lost: next(6) == 0,
                }
            }
        })
        .collect()
}

fn built() -> Pins {
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    m
}

#[test]
fn the_machine_keeps_the_laws_of_every_state_machine() {
    for seed in 0..200 {
        let inputs = inputs(seed, 40);
        noxerve_machine::law::determinism(built, &inputs).unwrap();
        noxerve_machine::law::whole_state(built(), &inputs).unwrap();
    }
}

#[test]
fn a_worker_alone_catches_up_at_once() {
    let mut m = Pins::new(1, 7);
    m.restore([], true);
    let trace = run(
        &mut m,
        [catch_up(vec![], false), Input::Complete, Input::Stored],
    );
    assert_eq!(
        trace,
        vec![
            vec![Output::Learned(BTreeMap::new())],
            vec![],
            vec![Output::Settled]
        ]
    );
}

/// A worker that was down all the while another caught up is asked as it
/// comes back, and for every pin: what it leaves out as known to all may be
/// known to nobody who answered.
#[test]
fn a_worker_that_comes_back_is_asked_for_all_it_knows() {
    let seen = [1, 3];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![3], true), &mut out);
    m.step(Input::View(vec![1, 3]), &mut out);
    m.step(Input::Complete, &mut out);
    m.step(answer(3, &seen, true), &mut out);
    m.step(workers(&m, 3, &seen), &mut out);
    assert!(
        out.iter().any(|o| matches!(o, Output::Learned(_))),
        "{out:?}"
    );
    out.clear();
    m.step(Input::Stored, &mut out);
    assert_eq!(m.unheard(), [2]);
    out.clear();
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    let asked = |o: &Output| {
        matches!(
            o,
            Output::Ask {
                to: 2,
                all: true,
                ..
            }
        )
    };
    assert!(matches!(&out[..], [o] if asked(o)), "{out:?}");
}

/// A first set is in use once a majority of its own members are known to
/// be pinned to it, from any source, or once it is certified. A pin named
/// twice counts once, and one of a worker outside the set not at all.
#[test]
fn first_sets_in_use_count_each_member_once() {
    let firsts = |pinned: &[(&[WorkerId], WorkerId)], certified: &[&[WorkerId]]| {
        let pinned = pinned.iter().map(|(s, w)| (s.to_vec(), *w));
        Pins::firsts_in_use(pinned, certified.iter().map(|s| s.to_vec()), [])
    };
    let three: &[WorkerId] = &[1, 3, 4];
    assert!(firsts(&[(three, 1), (three, 1), (three, 2)], &[]).is_empty());
    assert_eq!(firsts(&[(three, 1), (three, 3)], &[]), [three]);
    let two = firsts(&[(&[4], 4), (three, 1), (three, 3)], &[]);
    assert_eq!(two, [three.to_vec(), vec![4]]);
    assert_eq!(firsts(&[(&[4], 4)], &[three, three]).len(), 2);
    let pinned = [(vec![4], 4)].into_iter();
    let grown = Pins::firsts_in_use(pinned, [three.to_vec()], [vec![4]]);
    assert_eq!(grown, [three], "a first set that grew is in use no more");
}

/// A catch-up after a loss of state waits for a worker it asked that
/// membership declared dead, which may come back with its state: it leaves
/// the view and its links close, and the catch-up still waits. It waits
/// no more once that worker answers that it lost its state too.
#[test]
fn a_catch_up_waits_for_a_worker_declared_dead_until_it_says_its_state_is_lost() {
    let seen = [1, 2];
    let mut m = Pins::new(1, 7);
    m.restore([2], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![2], true), &mut out);
    m.step(Input::View(vec![1, 2]), &mut out);
    m.step(Input::Complete, &mut out);
    // Declared dead: out of the view, its links closed.
    m.step(Input::View(vec![1]), &mut out);
    m.step(Input::Gone(2), &mut out);
    let learned = |out: &[Output]| out.iter().any(|o| matches!(o, Output::Learned(_)));
    assert!(!learned(&out), "{out:?}");
    assert!(m.is_catching_up());
    out.clear();
    m.step(lost_too(2, &seen), &mut out);
    assert!(learned(&out), "{out:?}");
    // It has not heard worker 2, and asks it again once it caught up.
    assert_eq!(m.unheard(), [2]);
}

/// A worker that lost its state and has not caught up may hold a replica
/// that it recovered since, and that a later write quorum counted. A
/// catch-up that hears from it does not take what it names: its answer is
/// not complete. It keeps it as not heard instead, so it withholds every
/// first set of which those not heard, with itself, may be a quorum, and
/// takes the key's pin once that worker answers in full.
#[test]
fn a_catch_up_withholds_the_keys_of_a_worker_that_lost_its_state_too() {
    let seen = [1, 2, 3, 4];
    // Worker 4 is down, so the view holds three.
    let viewed = |mut input: Input| {
        if let Input::Listed { knows, .. } = &mut input {
            knows.view = tree_of([1, 2, 3]).digest();
        }
        input
    };
    let set = vec![1, 2, 4];
    let mut m = Pins::new(1, 7);
    m.restore([2, 3, 4], true);
    let mut out = Vec::new();
    m.step(catch_up(vec![2, 3], true), &mut out);
    m.step(Input::View(vec![1, 2, 3]), &mut out);
    m.step(Input::Complete, &mut out);
    // Worker 2 names key k, on a set with this worker and worker 4, but
    // it lost its state too and has not caught up; worker 3 names nothing.
    let mut lost = viewed(named(2, &seen, vec![(at_key(b"k"), first(set.clone()))]));
    if let Input::Listed {
        complete, lost: l, ..
    } = &mut lost
    {
        (*complete, *l) = (false, true);
    }
    m.step(lost, &mut out);
    m.step(viewed(answer(3, &seen, true)), &mut out);
    let learned = out.iter().find_map(|o| match o {
        Output::Learned(learned) => Some(learned.clone()),
        _ => None,
    });
    assert_eq!(learned, Some(BTreeMap::new()), "{out:?}");
    m.step(Input::Stored, &mut out);
    assert_eq!(m.unheard(), [2, 4]);
    assert!(
        m.withholds(&set, &register("r")),
        "the key's set is withheld"
    );
    // Caught up itself, worker 2 answers in full: its pin is taken.
    out.clear();
    m.step(
        viewed(named(2, &seen, vec![(at_key(b"k"), first(set.clone()))])),
        &mut out,
    );
    let told = out.iter().any(|o| match o {
        Output::Told { from: 2, pins } => pins.contains_key(&at_key(b"k")),
        _ => false,
    });
    assert!(told, "{out:?}");
    m.step(Input::Took(2), &mut out);
    assert_eq!(m.unheard(), [4]);
}
