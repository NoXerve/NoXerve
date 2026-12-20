//! Reconciliation messages (the `reconcile` module of noxerve-replication)
//! read from bytes, between two copies run in memory: a content of names
//! with texts, and a member list. The input is a script: deliver, drop or
//! change a message in flight, hand a copy bytes as if a third worker sent
//! them, compare, open or close a link, let a worker leave or enter the
//! view, or write. The two copies may
//! have different limits. No bytes may make a copy panic, every message a
//! copy sends is read, whatever the limits of the copy that reads it, bytes
//! are read only as the encoding of what they give, and a copy that covers
//! a range never stops covering it.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_machine::Machine;
use noxerve_membership::list::Entry;
use noxerve_membership::{Meta, Status, Update};
use noxerve_replication::reconcile::{
    Encoded, Input, Item, Limits, Message, Name, Output, Range, Reconciler,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

const STEPS: usize = 2_000;
const QUEUE: usize = 256;
/// The worker that only the script speaks for.
const OTHER: u64 = 9;

/// A text: the larger one wins.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Text(String);

impl Item<u64> for Text {
    fn join(&mut self, other: &Self) -> bool {
        let larger = other.0 > self.0;
        if larger {
            self.clone_from(other);
        }
        larger
    }

    fn hash128(&self, name: &u64) -> u128 {
        let mut h = u128::from(*name).wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835);
        for b in self.0.bytes() {
            h = (h ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013B);
        }
        h
    }

    fn weight(&self, _: &u64) -> u64 {
        12 + self.0.len() as u64
    }
}

impl Encoded<u64> for Text {
    type Name = u64;
    type Entry = (u64, String);

    fn name(name: &u64) -> u64 {
        *name
    }

    fn entry(&self, name: &u64) -> (u64, String) {
        (*name, self.0.clone())
    }

    fn read_name(form: u64) -> Option<u64> {
        Some(form)
    }

    fn read_entry((name, text): (u64, String)) -> Option<(u64, Self)> {
        Some((name, Text(text)))
    }
}

struct Script<'a>(&'a [u8]);

impl Script<'_> {
    fn byte(&mut self) -> u8 {
        let Some((&b, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        b
    }

    fn bytes(&mut self, n: usize) -> &[u8] {
        let n = n.min(self.0.len());
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The limits of a copy: small ones, which cut contents into many
/// messages, the least, the default, or the most the protocol reads.
fn limits(choice: u8) -> Limits {
    match choice % 4 {
        0 => Limits {
            parts: 3,
            eager: 40,
            piece: 400,
            sources: 2,
            kept: 2,
        },
        1 => Limits {
            parts: 2,
            eager: 0,
            piece: 256,
            sources: 1,
            kept: 1,
        },
        2 => Limits::default(),
        _ => Limits::MOST,
    }
}

/// Two copies, worker 1 whole and worker 2 joining from it and from
/// `OTHER`, and what is under way between them.
struct Net<N: Name, I: Item<N>> {
    copies: [Reconciler<N, I>; 2],
    queue: Vec<(u64, u64, Message<N, I>)>,
}

impl<N, I> Net<N, I>
where
    N: Name,
    I: Encoded<N>,
    I::Name: Serialize + DeserializeOwned,
    I::Entry: Serialize + DeserializeOwned,
{
    fn step(&mut self, at: u64, input: Input<N, I>) {
        let copy = &mut self.copies[at as usize - 1];
        let before = copy.covered().clone();
        let mut out = Vec::new();
        copy.step(input, &mut out);
        for r in before.iter() {
            assert!(
                copy.covered().covers(r),
                "worker {at} stopped covering {r:?}"
            );
        }
        for o in out {
            if let Output::Send(to, message) = o {
                let bytes = message.encode();
                assert_eq!(Message::decode(&bytes), Some(message.clone()));
                if to != OTHER {
                    if self.queue.len() >= QUEUE {
                        self.queue.remove(0);
                    }
                    self.queue.push((at, to, message));
                }
            }
        }
    }

    fn run(mut self, script: &mut Script<'_>, item: impl Fn(&mut Script<'_>) -> (N, I)) {
        for (at, others) in [(1, [2, OTHER]), (2, [1, OTHER])] {
            for w in others {
                self.step(at, Input::Entered(w));
            }
        }
        self.step(2, Input::CatchUp(vec![1, OTHER]));
        for _ in 0..STEPS {
            if script.is_empty() {
                break;
            }
            let op = script.byte();
            let at = 1 + u64::from(op >> 7);
            let arg = script.byte();
            match op % 8 {
                0 | 1 if !self.queue.is_empty() => {
                    let (from, to, message) =
                        self.queue.remove(usize::from(arg) % self.queue.len());
                    let message = if op % 8 == 1 {
                        // Changed in flight: a byte flipped.
                        let mut bytes = message.encode();
                        let i = usize::from(script.byte()) % bytes.len();
                        bytes[i] ^= script.byte() | 1;
                        match Message::decode(&bytes) {
                            Some(m) => m,
                            None => continue,
                        }
                    } else {
                        message
                    };
                    self.step(to, Input::Received(from, message));
                }
                2 if !self.queue.is_empty() => {
                    self.queue.remove(usize::from(arg) % self.queue.len());
                }
                3 => {
                    // Bytes from the script, as if the other worker sent them.
                    let bytes = script.bytes(usize::from(arg)).to_vec();
                    if let Some(message) = Message::<N, I>::decode(&bytes) {
                        assert_eq!(message.encode(), bytes);
                        self.step(at, Input::Received(OTHER, message));
                    }
                }
                4 => {
                    let with = if arg % 3 == 0 { OTHER } else { 3 - at };
                    let compare = Input::Compare {
                        with,
                        range: Range::all(),
                        differs: arg & 1 == 1,
                    };
                    self.step(at, compare);
                }
                5 => {
                    let w = if arg & 1 == 1 { OTHER } else { 3 - at };
                    self.queue
                        .retain(|(a, b, _)| !(*a == w && *b == at || *a == at && *b == w));
                    self.step(at, Input::Closed(w));
                }
                6 => {
                    // A link opens, or the other worker leaves the view or
                    // enters it again.
                    let w = if arg & 4 == 4 { OTHER } else { 3 - at };
                    let input = match arg % 3 {
                        0 => Input::Opened(w),
                        1 => Input::Left(w),
                        _ => Input::Entered(w),
                    };
                    self.step(at, input);
                }
                7 => {
                    let (name, item) = item(script);
                    self.step(at, Input::Join(name, item));
                }
                _ => {}
            }
        }
    }
}

fn update(script: &mut Script<'_>) -> (u64, Entry) {
    let id = u64::from(script.byte() % 6);
    let status = [Status::Alive, Status::Dead, Status::Left][usize::from(script.byte() % 3)];
    let addr = if script.byte() & 1 == 1 {
        String::new()
    } else {
        format!("w{id}")
    };
    let mut meta = Meta::new();
    let keys = script.byte();
    for (bit, key) in ["site", "a", "bb"].into_iter().enumerate() {
        if keys >> bit & 1 == 1 {
            meta.insert(key.to_string(), format!("{id}"));
        }
    }
    let update = Update {
        id,
        incarnation: u64::from(script.byte() % 4),
        status,
        addr,
        meta,
        accuser: None,
    };
    (id, Entry::new(&update))
}

fuzz_target!(|data: &[u8]| {
    let mut script = Script(data);
    let first = script.byte();
    let (one, two) = (limits(first >> 1), limits(first >> 3));
    match first & 1 {
        0 => {
            let text = |s: &mut Script<'_>| {
                let name = u64::from(s.byte() % 16);
                let n = usize::from(s.byte() % 24);
                let text = String::from_utf8_lossy(s.bytes(n)).into_owned();
                (name, Text(text))
            };
            let mut net = Net {
                copies: [Reconciler::founded(one), Reconciler::joining(two)],
                queue: Vec::new(),
            };
            for n in 0..12 {
                net.step(1, Input::Join(n, Text(format!("t{n}"))));
            }
            net.run(&mut script, text);
        }
        _ => {
            let mut net = Net {
                copies: [Reconciler::founded(one), Reconciler::joining(two)],
                queue: Vec::new(),
            };
            for id in 0..6 {
                let alive = Update {
                    id,
                    incarnation: 0,
                    status: Status::Alive,
                    addr: format!("w{id}"),
                    meta: Meta::new(),
                    accuser: None,
                };
                net.step(1, Input::Join(id, Entry::new(&alive)));
            }
            net.run(&mut script, update);
        }
    }
});
