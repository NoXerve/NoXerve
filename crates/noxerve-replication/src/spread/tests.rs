//! Tests of one worker that spreads writes: what leaves at once, what waits,
//! and what is dropped.

use noxerve_placement::{GroupSalt, View};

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

/// A link that is too slow gets nothing that waits, and its worker is to be
/// compared with.
#[test]
fn a_queue_is_bounded() {
    let mut w = worker();
    let mut behind = 0;
    for name in 0..=100 {
        let out = step(&mut w, Input::Own(name, flags(1)));
        behind += out.iter().filter(|o| **o == Output::Behind(2)).count();
        assert!(w.waiting() <= (FRAMES + 1) * 1000);
    }
    assert_eq!(behind, 1);
    // A new link to it takes what waits for the writer's next frame.
    let out = step(&mut w, Input::Closed(2));
    assert!(matches!(out.as_slice(), [Output::Send(2, writes)] if writes.len() == 10));
    assert_eq!(w.waiting(), 0);
    assert_eq!(step(&mut w, Input::Own(300, flags(1))), []);
    assert_eq!(step(&mut w, Input::Sent(2)).len(), 1);
}
