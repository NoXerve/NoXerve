//! Copies whose limits differ read each other: what a copy reads is bounded
//! by the protocol's limits ([`Limits::MOST`]), the same for every copy, and
//! a copy's own limits bound only what it asks and sends. And a changed
//! byte of a message is refused, by the encoding, by what no copy sends, or
//! by the one form of each message.

use std::collections::VecDeque;

use noxerve_machine::Machine;
use noxerve_replication::reconcile::{
    Encoded, Frame, Input, Item, Limits, Message, Output, Range, Reconciler,
};

/// Joins by (version, tag); ranks by version and a 2-bit fingerprint of the
/// tag.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Tagged {
    version: u64,
    tag: u64,
}

impl Item<u64> for Tagged {
    fn join(&mut self, o: &Self) -> bool {
        let key = |e: &Tagged| (e.version, e.tag % 4, e.tag);
        let newer = key(o) > key(self);
        if newer {
            *self = o.clone();
        }
        newer
    }

    fn hash128(&self, n: &u64) -> u128 {
        let h = blake3::hash(format!("{n} {} {}", self.version, self.tag).as_bytes());
        u128::from_be_bytes(h.as_bytes()[..16].try_into().expect("16 bytes"))
    }

    fn weight(&self, _: &u64) -> u64 {
        80
    }

    const RANKED: bool = true;

    fn rank(&self) -> Option<u128> {
        Some(u128::from(self.version) << 64 | u128::from(self.tag % 4))
    }
}

impl Encoded<u64> for Tagged {
    type Name = u64;
    type Entry = (u64, u64, u64);

    fn name(n: &u64) -> u64 {
        *n
    }

    fn entry(&self, n: &u64) -> (u64, u64, u64) {
        (*n, self.version, self.tag)
    }

    fn read_name(f: u64) -> Option<u64> {
        Some(f)
    }

    fn read_entry((n, version, tag): (u64, u64, u64)) -> Option<(u64, Self)> {
        Some((n, Tagged { version, tag }))
    }
}

type T = Reconciler<u64, Tagged>;

/// Delivers every message between `copies` as bytes, until none is under
/// way, starting with `out` of copy 0. Gives the messages; panics if one is
/// refused.
fn settle(copies: &mut [&mut T], out: Vec<Output<u64, Tagged>>) -> Vec<Message<u64, Tagged>> {
    let mut queue: VecDeque<_> = out.into_iter().map(|o| (0, o)).collect();
    let mut sent = Vec::new();
    while let Some((from, o)) = queue.pop_front() {
        if let Output::Send(to, m) = o {
            let bytes = m.encode();
            let read = Message::<u64, Tagged>::decode(&bytes);
            assert_eq!(read.as_ref(), Some(&m), "{to} refuses {from}'s message");
            sent.push(m.clone());
            let mut out = Vec::new();
            copies[to as usize].step(Input::Received(from, m), &mut out);
            queue.extend(out.into_iter().map(|o| (to, o)));
        }
    }
    sent
}

/// Copies with the largest limits and the least, each way round: each
/// reads all that the other sends, and they end equal.
#[test]
fn copies_with_different_limits_read_each_other() {
    let most = Limits::MOST;
    let least = Limits {
        parts: 2,
        eager: 0,
        piece: 1024,
        sources: 1,
        kept: 1,
    };
    for (la, lb) in [(least, most), (most, least)] {
        let (mut a, mut b) = (T::founded(la), T::founded(lb));
        for n in 0..2000 {
            b.step(
                Input::Join(n, Tagged { version: 1, tag: n }),
                &mut Vec::new(),
            );
        }
        for n in (0..2000).step_by(7) {
            a.step(
                Input::Join(n, Tagged { version: 2, tag: n }),
                &mut Vec::new(),
            );
        }
        a.step(
            Input::Join(5000, Tagged { version: 1, tag: 0 }),
            &mut Vec::new(),
        );
        for differs in [true, false] {
            let mut out = Vec::new();
            let compare = Input::Compare {
                with: 1,
                range: Range::all(),
                differs,
            };
            a.step(compare, &mut out);
            settle(&mut [&mut a, &mut b], out);
        }
        assert_eq!(
            a.content().digest(&Range::all()),
            b.content().digest(&Range::all())
        );
    }
}

/// What one flipped bit of honest messages comes to: bytes that don't
/// decode, a form that no copy sends, bytes that are not the form of what
/// they give, or another message that some copy sends. Each refusal is
/// reached.
#[test]
fn flipped_bits_reach_each_refusal() {
    let limits = Limits {
        parts: 3,
        eager: 40,
        piece: 400,
        sources: 2,
        kept: 2,
    };
    let (mut a, mut b) = (T::founded(limits), T::founded(limits));
    for n in 0..12 {
        b.step(
            Input::Join(n * 3, Tagged { version: 1, tag: n }),
            &mut Vec::new(),
        );
        if n % 2 == 0 {
            a.step(
                Input::Join(n * 3, Tagged { version: 0, tag: n }),
                &mut Vec::new(),
            );
        }
    }
    let mut out = Vec::new();
    let compare = Input::Compare {
        with: 1,
        range: Range::all(),
        differs: true,
    };
    a.step(compare, &mut out);
    let sent = settle(&mut [&mut a, &mut b], out);
    let (mut undecoded, mut refused, mut other_form, mut read) = (0, 0, 0, 0);
    for m in &sent {
        let bytes = m.encode();
        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut changed = bytes.clone();
                changed[at] ^= 1 << bit;
                match ciborium::from_reader::<Frame<u64, (u64, u64, u64)>, _>(changed.as_slice()) {
                    Err(_) => undecoded += 1,
                    Ok(frame) => match Message::<u64, Tagged>::read(frame) {
                        None => refused += 1,
                        Some(_) => match Message::<u64, Tagged>::decode(&changed) {
                            Some(m) => {
                                assert_eq!(m.encode(), changed);
                                read += 1;
                            }
                            None => other_form += 1,
                        },
                    },
                }
            }
        }
    }
    println!(
        "{} messages: {undecoded} changes don't decode, {refused} are refused as no copy sends \
         them, {other_form} are not the form of what they give, {read} are other messages",
        sent.len()
    );
    assert!(undecoded > 0 && refused > 0 && other_form > 0);
}
