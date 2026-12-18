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
}

const S: [WorkerId; 3] = [1, 2, 3];
const T: [WorkerId; 5] = [1, 2, 3, 4, 5];

fn on(set: &[WorkerId], from: &[WorkerId]) -> Copy {
    Copy {
        set: set.to_vec(),
        from: from.to_vec(),
        awaiting: false,
        sealed: None,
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

/// Runs the search of `me`, told of `set` that grew from `from`, over what
/// each worker holds; with the copies it takes, each different one once.
/// `None` if it needs a worker that does not answer.
fn search(
    me: WorkerId,
    (set, from): (&[WorkerId], &[WorkerId]),
    held: &[(WorkerId, Copy)],
) -> Option<(Vec<WorkerId>, Basis, Vec<Copy>)> {
    let mut s = Search::new(me, set.to_vec(), from.to_vec());
    loop {
        let (set, of) = match s.next(majority) {
            Next::Found(f) => {
                let mut copies: Vec<Copy> = f.copies.into_iter().cloned().collect();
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
    assert_eq!(s.set(), T);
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
