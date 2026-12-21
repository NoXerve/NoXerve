//! A search over copies written by hand, one rule at a time.

use super::*;

/// A copy: its set, the set that grew from, whether it awaits its install,
/// and the growth it sealed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Copy {
    set: Vec<WorkerId>,
    from: Vec<WorkerId>,
    awaiting: bool,
    sealed: Option<(u64, Vec<WorkerId>)>,
    used: bool,
}

impl Placed for Copy {
    type Ballot = u64;

    fn set(&self) -> &[WorkerId] {
        &self.set
    }

    fn from(&self) -> &[WorkerId] {
        &self.from
    }

    fn is_awaiting(&self) -> bool {
        self.awaiting
    }

    fn sealed(&self) -> Option<(u64, &[WorkerId])> {
        let (ballot, to) = self.sealed.as_ref()?;
        Some((*ballot, to))
    }

    fn proves_quorum(&self) -> bool {
        self.used || self.sealed.is_some()
    }
}

const S: [WorkerId; 3] = [1, 2, 3];
const T: [WorkerId; 5] = [1, 2, 3, 4, 5];

fn on(set: &[WorkerId], from: &[WorkerId]) -> Copy {
    Copy {
        set: set.to_vec(),
        from: from.to_vec(),
        awaiting: false,
        sealed: None,
        used: false,
    }
}

fn sealed(ballot: u64, to: &[WorkerId]) -> Copy {
    Copy {
        sealed: Some((ballot, to.to_vec())),
        ..on(&S, &[])
    }
}

fn awaiting() -> Copy {
    Copy {
        awaiting: true,
        ..on(&T, &S)
    }
}

fn majority(n: usize) -> usize {
    n / 2 + 1
}

/// Runs the search of `me`, told of `set` that grew from `from`, which
/// placement gives too, over what each worker holds; with the copies it
/// takes, each different one once. `None` if it needs a worker that does not
/// answer, or waits.
fn search(
    me: WorkerId,
    (set, from): (&[WorkerId], &[WorkerId]),
    held: &[(WorkerId, Copy)],
) -> Option<(Vec<WorkerId>, Basis, Vec<Copy>)> {
    let mut s: Search<Copy> = Search::new(me, set.to_vec(), from.to_vec());
    s.places(set);
    loop {
        let (set, of) = match s.next(majority) {
            Next::Found(f) => {
                let mut copies: Vec<Copy> = f.copies.into_iter().map(|(_, c)| c.clone()).collect();
                copies.sort_by_key(|c| (c.set.len(), c.sealed.clone()));
                copies.dedup();
                return Some((f.set, f.basis, copies));
            }
            Next::Read { set, of } => (set, of),
        };
        let mut answers = held.iter().filter(|(w, _)| of.contains(w)).peekable();
        answers.peek()?;
        for (w, copy) in answers {
            let copy = copy.clone();
            let answer = Answer {
                resolved: true,
                copy,
            };
            s.take(*w, &set, answer);
        }
    }
}

#[test]
fn sets_are_ordered_by_inclusion() {
    assert!(precedes(&S, &T) && precedes(&[], &S));
    assert!(!precedes(&T, &S) && !precedes(&S, &S));
    assert!(!precedes(&S, &[1, 2, 4, 5]));
}

/// The set it was told of may be long gone: it follows the sets that the
/// copies name, and a set that only their seals name.
#[test]
fn a_search_follows_the_sets_it_reads_of() {
    let held = [
        (1, on(&S, &[])),
        (2, on(&T, &S)),
        (4, on(&T, &S)),
        (5, on(&T, &S)),
    ];
    let (set, basis, copies) = search(3, (&S, &[]), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&T[..], Basis::Installed));
    assert_eq!(copies, [on(&T, &S)]);

    let held = [
        (1, sealed(1, &T)),
        (2, sealed(1, &T)),
        (4, on(&T, &S)),
        (5, on(&T, &S)),
    ];
    let (set, basis, _) = search(3, (&S, &[]), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&T[..], Basis::Installed));
}

/// Nobody is installed in a set that only a seal names: whether it was
/// decided is not known, and the copy answered for nothing there. It goes
/// back to its set, with the seal.
#[test]
fn a_set_that_is_not_known_to_be_decided_takes_no_copy() {
    let held = [
        (1, sealed(1, &T)),
        (2, sealed(2, &T)),
        (4, on(&S, &[])),
        (5, on(&S, &[])),
    ];
    let (set, basis, copies) = search(3, (&S, &[]), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&S[..], Basis::Installed));
    assert_eq!(copies, [sealed(1, &T), sealed(2, &T)]);
    // It read the wider set too, so it needs enough of it.
    assert_eq!(search(3, (&S, &[]), &held[..2]), None);
}

/// Of a set known to be decided, in which nobody read was installed, a
/// member of the set before begins with the seal of the largest ballot; a
/// worker that joins awaits its install.
#[test]
fn a_decided_set_begins_with_what_the_largest_ballot_sealed() {
    let held = [
        (1, sealed(4, &T)),
        (2, sealed(7, &T)),
        (4, awaiting()),
        (5, awaiting()),
    ];
    let (set, basis, copies) = search(3, (&T, &S), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&T[..], Basis::Sealed));
    assert_eq!(copies, [sealed(7, &T)]);

    let held = [
        (1, sealed(4, &T)),
        (2, sealed(7, &T)),
        (3, sealed(7, &T)),
        (5, awaiting()),
    ];
    let (set, basis, copies) = search(4, (&T, &S), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&T[..], Basis::Awaiting));
    assert!(copies.is_empty());
}

/// A member of the set before that has moved on shows no seal of it. It
/// says where the object is, which is enough.
#[test]
fn a_member_that_moved_on_is_followed() {
    let held = [
        (1, sealed(4, &T)),
        (2, on(&T, &S)),
        (4, awaiting()),
        (5, awaiting()),
    ];
    let (set, basis, copies) = search(3, (&S, &[]), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&T[..], Basis::Installed));
    assert_eq!(copies, [on(&T, &S)]);
}

/// A worker that the set does not hold has no copy there.
#[test]
fn a_worker_outside_the_set_holds_nothing_of_it() {
    let held = [(1, on(&S, &[])), (2, on(&S, &[]))];
    let (set, basis, copies) = search(9, (&S, &[]), &held).unwrap();
    assert_eq!((set.as_slice(), basis), (&S[..], Basis::Outside));
    assert!(copies.is_empty());
    assert_eq!(search(9, (&S, &[]), &held[..1]), None);
}

/// An answer that does not know what its worker answered before counts for
/// nothing, but leads to the set it names.
#[test]
fn an_answer_that_is_not_resolved_only_leads_on() {
    let mut s = Search::new(3, S.to_vec(), Vec::new());
    let copy = on(&T, &S);
    let resolved = false;
    s.take(1, &S, Answer { resolved, copy });
    assert_eq!(s.sets(), [T]);
    let Next::Read { set, of } = s.next(majority) else {
        panic!("nobody has answered");
    };
    assert_eq!((set.as_slice(), of.as_slice()), (&T[..], &[1, 2, 4, 5][..]));
}

/// A set that only a request named counts once a quorum of it belongs to
/// it, or once a copy names a wider one.
#[test]
fn a_set_that_a_request_named_needs_a_quorum_that_belongs_to_it() {
    let mut s = Search::claimed(3, S.to_vec());
    let answer = |copy| Answer {
        resolved: true,
        copy,
    };
    s.take(1, &S, answer(on(&S, &[])));
    s.take(2, &S, answer(on(&[], &[])));
    assert!(matches!(s.next(majority), Next::Read { .. }));
    // Worker 2 has taken the set since.
    s.take(2, &S, answer(on(&S, &[])));
    assert!(matches!(s.next(majority), Next::Found(_)));
}

/// Two first sets: `F` was chosen while worker 4 was not there yet, or `G`
/// was with it.
const F: [WorkerId; 3] = S;
const G: [WorkerId; 4] = [1, 2, 3, 4];

fn used(set: &[WorkerId]) -> Copy {
    Copy {
        used: true,
        ..on(set, &[])
    }
}

/// Worker 2 missed the write that 1 and 3 stored on `F`, and took `G` since.
/// Nobody else did, so a quorum of `G` never belonged to it, and worker 3
/// finds `F` again, whichever of the two it was told of.
#[test]
fn a_first_set_that_one_worker_took_alone_is_not_followed() {
    let held = [(1, used(&F)), (2, on(&G, &[])), (4, on(&F, &[]))];
    for told in [&F[..], &G[..]] {
        let (set, basis, copies) = search(3, (told, &[]), &held).unwrap();
        assert_eq!((set.as_slice(), basis), (&F[..], Basis::Installed));
        assert_eq!(copies, [used(&F)]);
    }
    // Without a write on `F`, worker 4 could have made the quorum of `G`: it
    // is waited for.
    let held = [(1, on(&F, &[])), (2, on(&G, &[]))];
    for told in [&F[..], &G[..]] {
        assert_eq!(search(3, (told, &[]), &held), None);
    }
}

/// `F` is named by worker 1 alone, and only worker 3's own vote could have
/// chosen it. It takes `F` if a write proves that a quorum did, or if
/// placement gives `F` still; else it waits, until 2 and 4 took another.
#[test]
fn a_stray_first_set_is_not_completed() {
    const H: [WorkerId; 3] = [2, 3, 4];
    let of = |one: Copy, two: Copy, four: Copy, placed: &[WorkerId]| {
        let mut s: Search<Copy> = Search::new(3, F.to_vec(), Vec::new());
        s.places(placed);
        for set in [&F[..], &H[..]] {
            for (w, copy) in [(1, &one), (2, &two), (4, &four)] {
                let (resolved, copy) = (true, copy.clone());
                s.take(w, set, Answer { resolved, copy });
            }
        }
        match s.next(majority) {
            Next::Found(found) => Some(found.set),
            Next::Read { of, .. } => {
                assert!(of.is_empty(), "everyone answered");
                None
            }
        }
    };
    let (f, h, none) = (|| on(&F, &[]), || on(&H, &[]), || on(&[], &[]));
    assert_eq!(of(f(), none(), none(), &H), None);
    assert_eq!(of(f(), none(), none(), &F).unwrap(), F);
    assert_eq!(of(used(&F), none(), none(), &H).unwrap(), F);
    // Worker 4 alone took `H`: `F` is as possible as before.
    assert_eq!(of(f(), none(), h(), &H), None);
    assert_eq!(of(f(), h(), h(), &H).unwrap(), H);
    // Nobody took any: worker 3 voted for none that counts.
    assert!(of(none(), none(), none(), &H).unwrap().is_empty());
}

/// With worker 4 on `G`, a quorum of it belongs to it without 3 or with it,
/// and `F` can have had one only with 3: both are possible. The one that a
/// write completed on is taken, and none if there was no write.
#[test]
fn of_two_possible_first_sets_the_one_in_use_is_taken() {
    let of = |one: Copy, two: Copy, four: Copy| {
        let held = [(1, one), (2, two), (4, four)];
        search(3, (&F, &[]), &held).map(|(set, ..)| set)
    };
    let (f, g) = (|| on(&F, &[]), || on(&G, &[]));
    assert_eq!(of(f(), g(), g()), None);
    assert_eq!(of(f(), g(), used(&G)).unwrap(), G);
    assert_eq!(of(used(&F), g(), g()).unwrap(), F);
    assert_eq!(of(used(&F), g(), used(&G)), None);
}

/// The key was first used on [1, 2], and has not been written; worker 3
/// joined since, and placement over all three gives [1, 2, 3]. Worker 1
/// lost its state: worker 2 belongs to [1, 2], every quorum of which holds
/// 2, so [1, 2] is the key's, whatever placement gives. Counted as before,
/// by a quorum without 1 or by placement, it waits for ever, though 2 and
/// 3 answered. A set of one is not taken so.
#[test]
fn a_set_of_two_whose_other_member_belongs_to_it_is_taken() {
    let of = |small: bool, held: &[(WorkerId, Copy)], set: &[WorkerId]| {
        let mut s: Search<Copy> = Search::new(1, set.to_vec(), Vec::new());
        s.places(&[1, 2, 3]);
        if !small {
            s.without_small_sets();
        }
        for (w, copy) in held {
            let (resolved, copy) = (true, copy.clone());
            s.take(*w, set, Answer { resolved, copy });
        }
        match s.next(majority) {
            Next::Found(found) => Some(found.set),
            Next::Read { of, .. } => {
                assert!(of.is_empty(), "everyone answered");
                None
            }
        }
    };
    let held = [(2, on(&[1, 2], &[])), (3, on(&[1, 2], &[]))];
    assert_eq!(of(true, &held, &[1, 2]), Some(vec![1, 2]));
    assert_eq!(of(false, &held, &[1, 2]), None);
    // Another possible first set, [1, 3], which 3 belongs to: either may
    // have had 1's vote.
    let held = [(2, on(&[1, 2], &[])), (3, on(&[1, 3], &[]))];
    let mut s: Search<Copy> = Search::new(1, vec![1, 2], Vec::new());
    s.name(&[1, 3], &[]);
    s.places(&[1, 2, 3]);
    for set in [&[1, 2][..], &[1, 3][..]] {
        for (w, copy) in &held {
            s.take(
                *w,
                set,
                Answer {
                    resolved: true,
                    copy: copy.clone(),
                },
            );
        }
    }
    assert!(matches!(s.next(majority), Next::Read { .. }));
    // A set of one: its member alone knows it.
    assert_eq!(of(true, &[(3, on(&[1], &[]))], &[1]), None);
}

/// Workers 3 and 4 both lost their state, and worker 1 alone is known to
/// belong to the one set, which placement gives. Worker 4 waits for what 3
/// takes, and 3 does not wait for 4. A write that 1 holds ends both searches.
#[test]
fn workers_that_lost_their_state_tell_a_first_set_in_turn() {
    let told = |me: WorkerId, other: WorkerId, one: Copy| {
        let mut s = Search::new(me, T.to_vec(), Vec::new());
        s.places(&T);
        for (w, copy) in [(1, one), (2, on(&[], &[])), (5, on(&[], &[]))] {
            let resolved = true;
            s.take(w, &T, Answer { resolved, copy });
        }
        let (resolved, copy) = (false, on(&T, &[]));
        s.take(other, &T, Answer { resolved, copy });
        s
    };
    let ends = |s: &Search<Copy>| matches!(s.next(majority), Next::Found(f) if f.set == T);
    let first = || on(&T, &[]);
    assert!(ends(&told(3, 4, first())));
    let mut four = told(4, 3, first());
    let Next::Read { of, .. } = four.next(majority) else {
        panic!("worker 3 goes first");
    };
    assert_eq!(of, [3]);
    let (resolved, copy) = (true, first());
    four.take(3, &T, Answer { resolved, copy });
    assert!(ends(&four));
    assert!(ends(&told(3, 4, used(&T))) && ends(&told(4, 3, used(&T))));
}

/// One state of the workers 1 to 4 just before a loss: the first set each
/// belongs to, and whether it holds a mark.
type Held = [Option<(&'static [WorkerId], bool)>; 4];

/// Every state that operations on `F` and `G` leave, each with the set that
/// an operation completed on, if one did. Worker 4 joined last, so it
/// belongs to `G` only if no quorum ever belonged to `F`; and only a quorum
/// of a set lets an operation store.
fn states() -> Vec<(Held, Option<&'static [WorkerId]>)> {
    let sets: [Option<&'static [WorkerId]>; 3] = [None, Some(&F), Some(&G)];
    let mut all = Vec::new();
    for code in 0..3usize.pow(4) {
        let on: Vec<_> = (0..4).map(|w| sets[code / 3usize.pow(w) % 3]).collect();
        let votes = |set: &[WorkerId]| on.iter().filter(|s| **s == Some(set)).count();
        let chosen = [&F[..], &G[..]].map(|set| votes(set) >= majority(set.len()));
        if on[3] == Some(&F[..]) || (on[3] == Some(&G[..]) && chosen[0]) {
            continue;
        }
        for marks in 0..16u32 {
            let mut held: Held = [None; 4];
            for w in 0..4 {
                held[w] = on[w].map(|set| (set, marks & 1 << w != 0));
            }
            let marked = |set: &[WorkerId]| {
                let of = held.iter().flatten().filter(|(s, m)| *s == set && *m);
                of.count()
            };
            let unfounded = (marked(&F) > 0 && !chosen[0]) || (marked(&G) > 0 && !chosen[1]);
            if unfounded || marks.count_ones() as usize != marked(&F) + marked(&G) {
                continue;
            }
            let done = [&F[..], &G[..]]
                .into_iter()
                .find(|set| marked(set) >= majority(set.len()));
            all.push((held, done));
        }
    }
    all
}

/// The searches of the workers `lost` end, in some order, with the workers
/// `down` silent. Returns what each worker belongs to after that, and who
/// did not find out. `mute` hides the marks.
fn settle(held: &Held, lost: &[WorkerId], down: &[WorkerId], mute: bool) -> (Held, Vec<WorkerId>) {
    let (mut held, mut left) = (*held, lost.to_vec());
    let of = |held: &Held, w: WorkerId| held[w as usize - 1];
    let named: BTreeSet<&[WorkerId]> = (1..=4)
        .filter(|w| !lost.contains(w) && !down.contains(w))
        .filter_map(|w| Some(of(&held, w)?.0))
        .collect();
    let mut moved = true;
    while std::mem::take(&mut moved) {
        for me in left.clone() {
            let mut names = named.iter();
            let Some(first) = names.next() else {
                // Nobody told it of a set: it has nothing to search.
                return (held, left);
            };
            let mut s: Search<Copy> = Search::new(me, first.to_vec(), Vec::new());
            names.for_each(|set| s.name(set, &[]));
            s.places(&G);
            let found = loop {
                let (set, ask) = match s.next(majority) {
                    Next::Found(f) => {
                        break Some((f.set, f.basis, f.copies.iter().any(|(_, c)| c.used)));
                    }
                    Next::Read { set, of } => (set, of),
                };
                let before = s.clone();
                for w in ask.into_iter().filter(|w| !down.contains(w)) {
                    let copy = match of(&held, w).filter(|_| !left.contains(&w)) {
                        Some((set, mark)) if mark && !mute => used(set),
                        Some((set, _)) => on(set, &[]),
                        None => on(&[], &[]),
                    };
                    let resolved = !left.contains(&w);
                    s.take(w, &set, Answer { resolved, copy });
                }
                if s == before {
                    break None;
                }
            };
            let Some((set, basis, mark)) = found else {
                continue;
            };
            let set: &'static [WorkerId] = if set == F { &F } else { &G };
            let on = basis == Basis::Installed;
            held[me as usize - 1] = on.then_some((set, mark));
            left.retain(|w| *w != me);
            moved = true;
        }
    }
    (held, left)
}

/// Every state, every loss of one or two workers, and every worker down: no
/// search takes a set other than the one an operation completed on, and
/// those it ends on hold the operation's mark again. With nobody down every
/// search ends, if the two that lost their state leave a quorum's rest of
/// the set in use. Without the marks some searches wait, and none is wrong.
#[test]
fn no_loss_hides_the_first_set_in_use() {
    let check = |mute: bool| {
        let mut waits = 0;
        for (held, done) in states() {
            for losses in 1..16u32 {
                if losses.count_ones() > 2 {
                    continue;
                }
                let of = |bits: u32| -> Vec<WorkerId> {
                    (1..=4).filter(|w| bits & 1 << (w - 1) != 0).collect()
                };
                let lost = of(losses);
                for down in (0..16u32).filter(|d| d & losses == 0 && d.count_ones() < 3) {
                    // As many losses as the set in use can bear.
                    let bears = |set: &&[WorkerId]| {
                        let gone = lost.iter().filter(|w| set.contains(w)).count();
                        gone < majority(set.len())
                    };
                    let Some(set) = done.filter(bears) else {
                        continue;
                    };
                    let (after, left) = settle(&held, &lost, &of(down), mute);
                    let wrong = lost.iter().any(|w| {
                        !left.contains(w)
                            && set.contains(w)
                            && after[*w as usize - 1] != Some((set, !mute))
                    });
                    waits += usize::from(down == 0 && !left.is_empty());
                    assert!(!wrong, "{held:?} lost {lost:?} down {down:b}: {after:?}");
                    assert!(
                        mute || down != 0 || left.is_empty(),
                        "{held:?} lost {lost:?}: {left:?} do not find out"
                    );
                }
            }
        }
        waits
    };
    assert_eq!(check(false), 0);
    assert!(check(true) > 0);
}
