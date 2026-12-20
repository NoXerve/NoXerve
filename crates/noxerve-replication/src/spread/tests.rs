//! Tests of one worker that spreads writes: what leaves at once, what waits,
//! and what is dropped.

use noxerve_placement::{GroupSalt, View};
use std::collections::{BTreeMap, VecDeque};

use proptest::prelude::*;

use super::*;

/// The larger version wins; a version with a flag wins over nothing but a
/// lesser one, so two of them are not comparable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Flags(u8, u64);

impl Item<u64> for Flags {
    fn join(&mut self, other: &Self) -> bool {
        let flags = self.0 | other.0;
        let changed = flags != self.0;
        self.0 = flags;
        changed
    }

    fn hash128(&self, name: &u64) -> u128 {
        u128::from(*name) << 8 | u128::from(self.0)
    }

    fn weight(&self, _: &u64) -> u64 {
        self.1
    }
}

type Worker = Spreader<u64, Flags>;

fn flags(flags: u8) -> Flags {
    Flags(flags, 91)
}

/// A write of worker 1 as it leaves in a frame whose first write is
/// `first`.
fn sent(first: u64, name: u64) -> Write<u64, Flags> {
    Write {
        writer: 1,
        tree: flags(1).hash128(&first) as u32,
        name,
        item: flags(1),
    }
}

/// Worker 1 in a group of two, whose frames hold ten writes.
fn worker() -> Worker {
    let salt = GroupSalt::derive(b"spread");
    let trees = RotatedTrees::new(&salt, &View::new(0, [1, 2]), |_| None);
    Spreader::new(1, trees, 1000)
}

fn step(w: &mut Worker, input: Input<u64, Flags>) -> Vec<Output<u64, Flags>> {
    let mut out = Vec::new();
    w.step(input, &mut out);
    out
}

/// A lone write leaves at once. Those that come meanwhile leave together,
/// in full frames, each frame with one tree.
#[test]
fn a_lone_write_leaves_at_once_and_a_burst_in_few_frames() {
    let mut w = worker();
    let one = step(&mut w, Input::Own(0, flags(1)));
    assert_eq!(one, [Output::Send(2, vec![sent(0, 0)])]);
    for name in 1..=25 {
        assert_eq!(step(&mut w, Input::Own(name, flags(1))), []);
    }
    let mut frames = Vec::new();
    for _ in 0..6 {
        for o in step(&mut w, Input::Sent(2)) {
            let Output::Send(2, writes) = o else {
                panic!("{o:?}");
            };
            assert!(writes.iter().all(|w| w.tree == writes[0].tree));
            assert!(weight(&writes) <= 1000);
            frames.push(writes.iter().map(|w| w.name).collect::<Vec<_>>());
        }
    }
    let all: Vec<Vec<u64>> = vec![(1..=10).collect(), (11..=20).collect(), (21..=25).collect()];
    assert_eq!(frames, all);
    assert_eq!(w, worker(), "nothing is left over");
}

/// Its own writes of one name that wait become one, their join.
#[test]
fn own_writes_of_one_name_join() {
    let mut w = worker();
    step(&mut w, Input::Own(0, flags(1)));
    step(&mut w, Input::Own(7, flags(0b01)));
    step(&mut w, Input::Own(7, flags(0b10)));
    assert_eq!(w.waiting(), 91);
    let out = step(&mut w, Input::Sent(2));
    let [Output::Send(2, writes)] = out.as_slice() else {
        panic!("{out:?}");
    };
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].item, flags(0b11));
}

/// Of the writes of one name that wait for a link, those that say less than
/// another are dropped, whichever came first.
#[test]
fn only_writes_that_say_something_wait() {
    let mut queue = Queue::new();
    let write = |f| Write {
        writer: 3,
        tree: 0,
        name: 7,
        item: flags(f),
    };
    for f in [0b01, 0b10, 0b01, 0b10, 0b111, 0b11] {
        queue.push(write(f));
    }
    assert_eq!(queue.take(1000), [write(0b111)]);
    for f in [0b01, 0b10] {
        queue.push(write(f));
    }
    assert_eq!(queue.weight, 182, "neither says what the other does");
}

/// A link that is too slow gets nothing that waits, and its worker is told
/// that it missed the writes of their trees.
#[test]
fn a_queue_is_bounded() {
    let mut w = worker();
    let mut missed = Vec::new();
    // Writes of 91 B: the bound is passed once.
    for name in 0..=FRAMES * 1000 / 91 + 20 {
        for o in step(&mut w, Input::Own(name, flags(1))) {
            if let Output::Missed(to, _, trees) = o {
                missed.push((to, trees));
            }
        }
        assert!(w.waiting() <= (FRAMES + 1) * 1000);
    }
    assert_eq!(missed.len(), 1);
    let (to, trees) = &missed[0];
    assert_eq!(*to, 2);
    assert!(!trees.is_empty() && trees.iter().all(|(writer, _)| *writer == 1));
    // A new link to it takes what waits for the writer's next frame.
    let out = step(&mut w, Input::Closed(2));
    assert!(matches!(out.as_slice(), [Output::Send(2, writes)] if !writes.is_empty()));
    assert_eq!(w.waiting(), 0);
    assert_eq!(step(&mut w, Input::Own(300, flags(1))), []);
    assert_eq!(step(&mut w, Input::Sent(2)).len(), 1);
}

/// Worker `me` of a group of `n`.
fn of(me: WorkerId, n: u64) -> Worker {
    let salt = GroupSalt::derive(b"spread");
    let trees = RotatedTrees::new(&salt, &View::new(0, 0..n), |_| None);
    Spreader::new(me, trees, 1000)
}

/// All that waits for the links of a worker is bounded together, however
/// many children it has across trees: beyond it, the link with the most
/// loses all of it, and is told the trees.
#[test]
fn what_waits_is_bounded_for_all_links() {
    let n = 40;
    let mut w = of(5, n);
    let mut missed = 0;
    for name in 0..20 * FRAMES * 10 {
        let writer = name % n;
        if writer == 5 {
            continue;
        }
        let write = Write {
            writer,
            tree: name as u32,
            name,
            item: flags(1),
        };
        for o in step(&mut w, Input::New(write)) {
            if let Output::Missed(_, _, trees) = o {
                assert!(!trees.is_empty());
                missed += 1;
            }
        }
        assert!(w.waiting() <= FRAMES * 1000, "{}", w.waiting());
    }
    assert!(missed > 0);
}

/// A worker told that it missed writes compares with the teller, once more
/// if it missed more meanwhile, and tells its own children in those trees
/// once it caught up.
#[test]
fn what_was_missed_is_told_down_the_trees_once_caught_up() {
    let n = 40;
    let mut w = of(5, n);
    let trees: Vec<Tree> = (0..30)
        .map(|t| (t % n, t as u32))
        .filter(|(w, _)| *w != 5)
        .collect();
    assert_eq!(
        step(&mut w, Input::Missed(9, 0, trees[..10].to_vec())),
        [behind(9)]
    );
    assert_eq!(step(&mut w, Input::Missed(9, 0, trees[10..].to_vec())), []);
    // It missed more since the comparison began: one more.
    assert_eq!(step(&mut w, Input::Caught(9)), [behind(9)]);
    // A link that closes ends no comparison.
    assert_eq!(step(&mut w, Input::Closed(9)), []);
    let mut told: BTreeMap<WorkerId, Vec<Tree>> = BTreeMap::new();
    for o in step(&mut w, Input::Caught(9)) {
        let Output::Missed(to, 0, trees) = o else {
            panic!("{o:?}");
        };
        assert!(told.insert(to, trees).is_none(), "one message per child");
    }
    for &(writer, tree) in &trees {
        for child in w.trees.children(writer, u64::from(tree), 5) {
            assert!(told[&child].contains(&(writer, tree)));
        }
    }
    let all: usize = told.values().map(Vec::len).sum();
    let expected: usize = trees
        .iter()
        .map(|&(writer, tree)| w.trees.children(writer, u64::from(tree), 5).len())
        .sum();
    assert_eq!(all, expected);
    assert_eq!(step(&mut w, Input::Caught(9)), [], "told once");
}

/// Writes that came along a tree and that the copy held already came by an
/// exchange: the worker sends them on to nobody, and tells its children in
/// their trees that they may lack them.
#[test]
fn what_was_had_already_is_told_down_its_trees() {
    let n = 40;
    let mut w = of(5, n);
    let trees: Vec<Tree> = (0..30u64)
        .map(|t| (t % n, t as u32))
        .filter(|(w, _)| *w != 5)
        .collect();
    let mut told: BTreeMap<WorkerId, Vec<Tree>> = BTreeMap::new();
    for o in step(&mut w, Input::Had(trees.clone())) {
        let Output::Missed(to, 0, trees) = o else {
            panic!("{o:?}");
        };
        assert!(told.insert(to, trees).is_none(), "one message per child");
    }
    for &(writer, tree) in &trees {
        for child in w.trees.children(writer, u64::from(tree), 5) {
            assert!(told[&child].contains(&(writer, tree)));
        }
    }
    assert!(!told.is_empty());
}

/// A worker told of trees of another view than its own compares with the
/// teller, and tells nobody of them.
#[test]
fn trees_of_another_view_are_told_of_to_nobody() {
    let mut w = of(5, 40);
    let trees = vec![(1, 7), (2, 8)];
    assert_eq!(step(&mut w, Input::Missed(9, 1, trees)), [behind(9)]);
    assert_eq!(step(&mut w, Input::Caught(9)), []);
}

/// If the worker it compares with leaves the view, it compares with the
/// writers of the trees instead, and for a writer that left as well, with
/// the nearest worker above the one that left in that tree of the view
/// before, which passed those writes on.
#[test]
fn a_worker_that_left_is_replaced_by_the_workers_that_hold_its_writes() {
    let mut w = of(5, 40);
    let trees = vec![(1, 7), (1, 8), (2, 9), (39, 3)];
    assert_eq!(step(&mut w, Input::Missed(9, 0, trees)), [behind(9)]);
    let before = w.trees.clone();
    let salt = GroupSalt::derive(b"spread");
    let view = View::new(1, (0..39).filter(|w| *w != 9));
    let after = RotatedTrees::new(&salt, &view, |_| None);
    // Above 9 in the tree of 39, the nearest that is still here.
    let mut holder = 9;
    while let Some(parent) = before.parent(39, 3, holder) {
        holder = parent;
        if holder != 5 && after.contains(holder) {
            break;
        }
    }
    assert!(after.contains(holder) && holder != 39, "{holder}");
    let out = step(&mut w, Input::View(after));
    let mut asked = vec![behind(1), behind(2), behind(holder)];
    asked.sort_by_key(|o| match o {
        Output::Behind(reconcile::Input::Compare { with, .. }) => *with,
        _ => unreachable!(),
    });
    asked.dedup();
    assert_eq!(out, asked);
    let told = |out: Vec<Output<u64, Flags>>| -> Vec<Tree> {
        let mut all: Vec<Tree> = out
            .into_iter()
            .flat_map(|o| match o {
                Output::Missed(_, 1, trees) => trees,
                o => panic!("{o:?}"),
            })
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    };
    assert_eq!(step(&mut w, Input::Caught(9)), [], "9 is gone");
    let mut all = Vec::new();
    for from in [1, 2, holder] {
        let trees = told(step(&mut w, Input::Caught(from)));
        assert!(
            trees.iter().all(|t| t.0 == from || t.0 == 39),
            "{from}: {trees:?}"
        );
        all.extend(trees);
    }
    all.sort_unstable();
    all.dedup();
    let below = |(writer, tree): Tree| !w.trees.children(writer, u64::from(tree), 5).is_empty();
    let expected: Vec<Tree> = [(1, 7), (1, 8), (2, 9), (39, 3)]
        .into_iter()
        .filter(|t| below(*t))
        .collect();
    assert_eq!(all, expected, "each tree is told of to the children in it");
}

/// A comparison that ended unfinished with a worker still in the view, as
/// one passed by a later start of itself, is asked again at the next
/// notice from it or the next view, never at once; with one that left, it
/// goes to the writers.
#[test]
fn a_comparison_that_ended_unfinished_is_asked_again() {
    let mut w = of(5, 40);
    assert_eq!(step(&mut w, Input::Missed(9, 0, vec![(1, 7)])), [behind(9)]);
    assert_eq!(step(&mut w, Input::Ended(9)), [], "not at once");
    assert_eq!(step(&mut w, Input::Missed(9, 0, vec![(1, 8)])), [behind(9)]);
    assert_eq!(step(&mut w, Input::Ended(9)), []);
    let same = w.trees.clone();
    assert_eq!(step(&mut w, Input::View(same)), [behind(9)]);
    // Once it ran to its end, the children in both trees are told.
    let tells = step(&mut of(5, 40), Input::Had(vec![(1, 7), (1, 8)]));
    assert_eq!(step(&mut w, Input::Caught(9)), tells);
    // With a worker that left the view: the writer instead.
    let mut w = of(5, 40);
    step(&mut w, Input::Missed(9, 0, vec![(1, 7)]));
    let salt = GroupSalt::derive(b"spread");
    let view = View::new(1, (0..40).filter(|w| *w != 9));
    w.trees = RotatedTrees::new(&salt, &view, |_| None);
    assert_eq!(step(&mut w, Input::Ended(9)), [behind(1)]);
}

proptest! {
    /// Workers whose views are one member apart: the trees differ, and a
    /// tree may come back to where it was. Notices that writes were missed
    /// still end, each comparison running to its end at once: each worker
    /// tells of a tree only what its parent in its own view told it, at
    /// most once for each tree and child.
    #[test]
    fn notices_end_between_views_one_member_apart(
        n in 4u64..30,
        split in any::<u64>(),
        trees in prop::collection::vec((any::<u64>(), any::<u32>()), 1..20),
        start in any::<u64>(),
    ) {
        let salt = GroupSalt::derive(b"spread");
        let small = RotatedTrees::new(&salt, &View::new(1, 0..n), |_| None);
        let large = RotatedTrees::new(&salt, &View::new(2, 0..=n), |_| None);
        let mut workers: Vec<Worker> = (0..=n)
            .map(|w| {
                let larger = w == n || (split >> (w % 64)) & 1 == 1;
                let trees = if larger { large.clone() } else { small.clone() };
                Spreader::new(w, trees, 1000)
            })
            .collect();
        let trees: Vec<Tree> = trees.into_iter().map(|(w, t)| (w % n, t)).collect();
        let start = start % n;
        let at = |w: WorkerId| usize::try_from(w).expect("small");
        let mut queue: VecDeque<(WorkerId, Output<u64, Flags>)> =
            step(&mut workers[at(start)], Input::Had(trees.clone()))
                .into_iter()
                .map(|o| (start, o))
                .collect();
        let bound = 2 * (n + 1) * trees.len() as u64;
        let mut notices = 0;
        while let Some((from, o)) = queue.pop_front() {
            let (to, input) = match o {
                Output::Missed(to, epoch, told) => {
                    notices += told.len() as u64;
                    prop_assert!(notices <= bound, "{notices} notices of {} trees", trees.len());
                    (to, Input::Missed(from, epoch, told))
                }
                Output::Behind(reconcile::Input::Compare { with, .. }) => (from, Input::Caught(with)),
                o => panic!("{o:?}"),
            };
            let out = step(&mut workers[at(to)], input);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
    }
}
