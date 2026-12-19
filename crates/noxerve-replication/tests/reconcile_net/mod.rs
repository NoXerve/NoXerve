//! Copies of one content, with links between them: what the law tests and
//! the counted costs of `reconcile` run on.

#![allow(dead_code, reason = "each test uses a part of it")]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_placement::balance::Rng;
use noxerve_replication::reconcile::{
    Input, Item, Limits, Message, Name, Output, Range, Reconciler,
};

/// A write of `weight` bytes: the larger version wins.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Write {
    pub version: u64,
    pub weight: u64,
}

impl Item<u64> for Write {
    fn join(&mut self, other: &Self) -> bool {
        let newer = (other.version, other.weight) > (self.version, self.weight);
        if newer {
            *self = other.clone();
        }
        newer
    }

    fn hash128(&self, name: &u64) -> u128 {
        let mut h = blake3::Hasher::new_derive_key("noxerve 2026 test write");
        for x in [*name, self.version, self.weight] {
            h.update(&x.to_be_bytes());
        }
        u128::from_be_bytes(h.finalize().as_bytes()[..16].try_into().unwrap())
    }

    fn weight(&self, _: &u64) -> u64 {
        self.weight
    }
}

pub type Copy = Reconciler<u64, Write>;

/// A name that takes 100 bytes in a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Long(pub u64);

impl Name for Long {
    fn successor(&self) -> Option<Self> {
        self.0.checked_add(1).map(Long)
    }

    fn weight(&self) -> u64 {
        100
    }
}

impl Item<Long> for Write {
    fn join(&mut self, other: &Self) -> bool {
        Item::<u64>::join(self, other)
    }

    fn hash128(&self, name: &Long) -> u128 {
        self.hash128(&name.0)
    }

    fn weight(&self, name: &Long) -> u64 {
        name.weight() + self.weight
    }
}

/// What a run sent.
#[derive(Clone, Debug, Default)]
pub struct Sent {
    pub frames: u64,
    pub bytes: u64,
    /// Per worker, the bytes it sent.
    pub by: BTreeMap<WorkerId, u64>,
    /// The heaviest message.
    pub heaviest: u64,
    pub questions: u64,
}

#[derive(Default)]
pub struct Net {
    pub copies: BTreeMap<WorkerId, Copy>,
    links: BTreeMap<(WorkerId, WorkerId), VecDeque<Message<u64, Write>>>,
    pub sent: Sent,
    /// The copy of a member that is lost, and may return.
    pub away: Option<Copy>,
    pub told: Vec<(WorkerId, Output<u64, Write>)>,
}

impl Net {
    pub fn add(&mut self, id: WorkerId, copy: Copy) {
        self.copies.insert(id, copy);
    }

    /// A whole copy that holds `items`.
    pub fn found(&mut self, id: WorkerId, limits: Limits, items: &BTreeMap<u64, Write>) {
        let mut copy = Copy::founded(limits);
        for (n, i) in items {
            copy.step(Input::Join(*n, i.clone()), &mut Vec::new());
        }
        self.add(id, copy);
    }

    pub fn step(&mut self, id: WorkerId, input: Input<u64, Write>) {
        let mut out = Vec::new();
        let Some(copy) = self.copies.get_mut(&id) else {
            return;
        };
        copy.step(input, &mut out);
        for o in out {
            match o {
                Output::Send(to, message) => {
                    let weight = message.weight();
                    self.sent.frames += 1;
                    self.sent.bytes += weight;
                    *self.sent.by.entry(id).or_default() += weight;
                    self.sent.heaviest = self.sent.heaviest.max(weight);
                    let asks = matches!(message, Message::Question(_) | Message::Compare(..));
                    self.sent.questions += u64::from(asks);
                    self.links.entry((id, to)).or_default().push_back(message);
                }
                o => self.told.push((id, o)),
            }
        }
    }

    pub fn compare(&mut self, id: WorkerId, with: WorkerId, differs: bool) {
        let range = Range::all();
        self.step(
            id,
            Input::Compare {
                with,
                range,
                differs,
            },
        );
    }

    /// Delivers a message of a link that `rng` draws. Returns whether there
    /// was one.
    pub fn deliver(&mut self, rng: &mut Rng) -> bool {
        self.links.retain(|_, q| !q.is_empty());
        if self.links.is_empty() {
            return false;
        }
        let at = rng.index(self.links.len());
        let (&(from, to), queue) = self.links.iter_mut().nth(at).expect("a link");
        let message = queue.pop_front().expect("a message");
        self.step(to, Input::Received(from, message));
        true
    }

    /// Delivers all that is under way, but nothing that is sent meanwhile:
    /// one way across every link. Returns whether there was anything.
    pub fn deliver_all(&mut self) -> bool {
        let links = std::mem::take(&mut self.links);
        for (&(from, to), queue) in &links {
            for message in queue {
                self.step(to, Input::Received(from, message.clone()));
            }
        }
        !links.is_empty()
    }

    /// Closes the link between two workers, with what was on it.
    pub fn close(&mut self, a: WorkerId, b: WorkerId) {
        for (x, y) in [(a, b), (b, a)] {
            self.links.remove(&(x, y));
            self.step(x, Input::Closed(y));
        }
    }

    /// A worker is gone, and every other one hears it.
    pub fn crash(&mut self, id: WorkerId) {
        self.lose(id);
    }

    /// A worker is cut off: every other one hears that it is gone, and it
    /// that they are. Returns its copy, which may be added again.
    pub fn lose(&mut self, id: WorkerId) -> Copy {
        let mut copy = self.copies.remove(&id).expect("a worker");
        self.links.retain(|(a, b), _| *a != id && *b != id);
        for other in self.ids() {
            self.step(other, Input::Left(id));
            copy.step(Input::Left(other), &mut Vec::new());
        }
        copy
    }

    pub fn ids(&self) -> BTreeSet<WorkerId> {
        self.copies.keys().copied().collect()
    }

    /// Delivers until no message is under way.
    pub fn run(&mut self, rng: &mut Rng) {
        while self.deliver(rng) {}
    }

    pub fn items(&self, id: WorkerId) -> BTreeMap<u64, Write> {
        let items = self.copies[&id].content().iter(&Range::all());
        items.map(|(n, i)| (*n, i.clone())).collect()
    }
}
