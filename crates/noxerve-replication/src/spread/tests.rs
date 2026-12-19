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

fn write(name: u64, flags: u8) -> Write<u64, Flags> {
    Write {
        writer: 1,
        name,
        item: Flags(flags, 91),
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

#[test]
fn a_lone_write_leaves_at_once_and_a_burst_in_few_frames() {
    let mut w = worker();
    let one = step(&mut w, Input::New(write(0, 1)));
    assert_eq!(one, [Output::Send(2, vec![write(0, 1)])]);
    for name in 1..=25 {
        assert_eq!(step(&mut w, Input::New(write(name, 1))), []);
    }
    let mut frames = Vec::new();
    while let [Output::Send(2, writes)] = step(&mut w, Input::Sent(2)).as_slice() {
        frames.push(writes.iter().map(|w| w.name).collect::<Vec<_>>());
    }
    let all: Vec<Vec<u64>> = vec![(1..=10).collect(), (11..=20).collect(), (21..=25).collect()];
    assert_eq!(frames, all);
    assert_eq!(w, worker(), "nothing is left over");
}

/// Of the writes of one name that wait, those that say less than another
/// are dropped, whichever came first.
#[test]
fn only_writes_that_say_something_wait() {
    let mut w = worker();
    step(&mut w, Input::New(write(0, 1)));
    for flags in [0b01, 0b10, 0b01, 0b10, 0b111, 0b11] {
        step(&mut w, Input::New(write(7, flags)));
    }
    assert_eq!(w.waiting(), 100);
    let out = step(&mut w, Input::Sent(2));
    assert_eq!(out, [Output::Send(2, vec![write(7, 0b111)])]);
    for flags in [0b01, 0b10] {
        step(&mut w, Input::New(write(7, flags)));
    }
    assert_eq!(w.waiting(), 200, "neither says what the other does");
}

/// A link that is too slow gets nothing that waits, and its worker is to be
/// compared with; the next write leaves as the link is free.
#[test]
fn a_queue_is_bounded() {
    let mut w = worker();
    step(&mut w, Input::New(write(0, 1)));
    let mut behind = 0;
    for name in 1..=100 {
        let out = step(&mut w, Input::New(write(name, 1)));
        behind += out.iter().filter(|o| **o == Output::Behind(2)).count();
        assert!(w.waiting() <= FRAMES * 1000);
    }
    assert_eq!(behind, 2);
    step(&mut w, Input::Closed(2));
    assert_eq!(w.waiting(), 0);
    assert_eq!(step(&mut w, Input::New(write(3, 1))).len(), 1);
}
