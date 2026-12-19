//! Spreading: one write goes to every copy of a content once, along a tree
//! that each worker works out for itself
//! ([`RotatedTrees`](noxerve_placement::fanout::rotated::RotatedTrees)).
//! What a worker misses, [`reconcile`](crate::reconcile) brings.
//!
//! # The rule
//!
//! A worker sends on its own writes, and a write that came along the tree
//! if its copy changed by it ([`Input::New`]). It sends nothing on that its
//! copy held already, and nothing that came by an exchange.
//!
//! - **It ends.** A copy changes at most once by one write, so each worker
//!   sends it on at most once, even if workers with different views form a
//!   circle.
//! - **A newer write stops an older one,** and nothing is lost: the newer
//!   one travels along its own tree to every copy.
//! - **At most once on a link.** In one tree a worker has one parent.
//!
//! # Links
//!
//! A link carries one frame of writes at a time. A write for a free link
//! leaves at once. One for a busy link waits, and what waits leaves as the
//! next frame when the last one has left, so a burst takes few frames and
//! nothing waits for time. Of two writes of one name that wait, the lesser
//! is dropped. More than [`FRAMES`] frames don't wait for one link: then all
//! of it is dropped, and the copies have to be compared
//! ([`Output::Behind`]). So a slow worker costs the others little memory.

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_placement::fanout::rotated::RotatedTrees;

use crate::reconcile::{Item, Name};

/// How many frames of writes may wait for one link.
pub const FRAMES: u64 = 4;

/// One write on its way: who made it, and the name with its item.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Write<N, I> {
    /// The worker that made it: the root of its tree.
    pub writer: WorkerId,
    /// The name written.
    pub name: N,
    /// What was written, as it left the writer.
    pub item: I,
}

impl<N: Name, I: Item<N>> Write<N, I> {
    /// About the bytes it takes in a frame.
    pub fn weight(&self) -> u64 {
        self.item.weight(&self.name) + 9
    }

    /// What turns its tree: the same for every worker.
    fn key(&self) -> u64 {
        self.item.hash128(&self.name) as u64
    }
}

/// What happens to a worker that spreads writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input<N, I> {
    /// The trees of the view of now.
    View(RotatedTrees),
    /// A write of this worker, or one that came along the tree and by which
    /// its copy changed.
    New(Write<N, I>),
    /// The last frame for this worker has left.
    Sent(WorkerId),
    /// The link to this worker closed, or the worker left the view.
    Closed(WorkerId),
}

/// What it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output<N, I> {
    /// Sends these writes to a worker, in one frame. [`Input::Sent`] says
    /// that it has left.
    Send(WorkerId, Vec<Write<N, I>>),
    /// This worker missed writes that waited for it: its copy has to be
    /// compared.
    Behind(WorkerId),
}

/// What waits for a busy link, the oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Queue<N, I> {
    writes: BTreeMap<u64, Write<N, I>>,
    /// The places of the writes of each name.
    places: BTreeMap<N, Vec<u64>>,
    /// The place of the next one.
    next: u64,
    weight: u64,
}

impl<N: Name, I: Item<N>> Queue<N, I> {
    fn new() -> Self {
        Self {
            writes: BTreeMap::new(),
            places: BTreeMap::new(),
            next: 0,
            weight: 0,
        }
    }

    /// Adds a write, unless one that waits says as much, and drops those
    /// that say less. Two that each say something the other does not both
    /// stay, as each has a tree of its own.
    fn push(&mut self, write: Write<N, I>) {
        let places = self.places.entry(write.name.clone()).or_default();
        let holds = |a: &I, b: &I| !a.clone().join(b);
        if places
            .iter()
            .any(|p| holds(&self.writes[p].item, &write.item))
        {
            return;
        }
        places.retain(|p| {
            let less = holds(&write.item, &self.writes[p].item);
            if less && let Some(old) = self.writes.remove(p) {
                self.weight -= old.weight();
            }
            !less
        });
        places.push(self.next);
        self.weight += write.weight();
        self.writes.insert(self.next, write);
        self.next += 1;
    }

    /// Takes the oldest writes that fit one frame, at least one.
    fn take(&mut self, piece: u64) -> Vec<Write<N, I>> {
        let mut frame = Vec::new();
        let mut weight = 0;
        while let Some(next) = self.writes.first_entry() {
            weight += next.get().weight();
            if weight > piece && !frame.is_empty() {
                break;
            }
            let (at, write) = next.remove_entry();
            self.weight -= write.weight();
            if let Some(places) = self.places.get_mut(&write.name) {
                places.retain(|p| *p != at);
                if places.is_empty() {
                    self.places.remove(&write.name);
                }
            }
            frame.push(write);
        }
        frame
    }
}

/// The state machine of one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spreader<N, I> {
    me: WorkerId,
    trees: RotatedTrees,
    /// The most that a frame holds, unless one write weighs more.
    piece: u64,
    /// The links that carry a frame, with what waits for each.
    busy: BTreeMap<WorkerId, Queue<N, I>>,
}

impl<N: Name, I: Item<N>> Spreader<N, I> {
    /// Worker `me`, in a view with these trees.
    pub fn new(me: WorkerId, trees: RotatedTrees, piece: u64) -> Self {
        Self {
            me,
            trees,
            piece,
            busy: BTreeMap::new(),
        }
    }

    /// The weight of all that waits.
    pub fn waiting(&self) -> u64 {
        self.busy.values().map(|q| q.weight).sum()
    }
}

impl<N: Name, I: Item<N>> Machine for Spreader<N, I> {
    type Input = Input<N, I>;
    type Output = Output<N, I>;

    fn step(&mut self, input: Input<N, I>, out: &mut Vec<Output<N, I>>) {
        match input {
            Input::View(trees) => self.trees = trees,
            Input::New(write) => {
                for to in self.trees.children(write.writer, write.key(), self.me) {
                    let Some(queue) = self.busy.get_mut(&to) else {
                        self.busy.insert(to, Queue::new());
                        out.push(Output::Send(to, vec![write.clone()]));
                        continue;
                    };
                    queue.push(write.clone());
                    if queue.weight > FRAMES * self.piece && queue.writes.len() > 1 {
                        *queue = Queue::new();
                        out.push(Output::Behind(to));
                    }
                }
            }
            Input::Sent(to) => {
                let Some(queue) = self.busy.get_mut(&to) else {
                    return;
                };
                let frame = queue.take(self.piece);
                if frame.is_empty() {
                    self.busy.remove(&to);
                } else {
                    out.push(Output::Send(to, frame));
                }
            }
            Input::Closed(to) => {
                self.busy.remove(&to);
            }
        }
    }
}

#[cfg(test)]
mod tests;
