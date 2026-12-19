//! Spreading: one write goes to every copy of a content once, along a tree
//! that each worker works out for itself
//! ([`RotatedTrees`](noxerve_placement::fanout::rotated::RotatedTrees)).
//! What a worker misses, [`reconcile`](crate::reconcile) brings.
//!
//! # The rule
//!
//! A worker sends on its own writes ([`Input::Own`]), and a write that came
//! along the tree if its copy changed by it ([`Input::New`]). It sends
//! nothing on that its copy held already, and nothing that came by an
//! exchange.
//!
//! **One tree for each frame of a writer.** The writes that leave their
//! writer in one frame share one tree, named in each of them: the tree of
//! the first one's hash. So the writes that waited for the writer's last
//! frame leave together, to two children, where one tree for each write
//! would send each of them alone. The next frame takes another tree, and the
//! load spreads over frames as it did over writes. A writer sends its next
//! frame once the last one has left for both its children, or once a piece
//! waits.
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

/// One write on its way: who made it, its tree, and the name with its item.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Write<N, I> {
    /// The worker that made it: the root of its tree.
    pub writer: WorkerId,
    /// What turns its tree: the same for the writes of one frame of the
    /// writer.
    pub tree: u32,
    /// The name written.
    pub name: N,
    /// What was written, as it left the writer.
    pub item: I,
}

impl<N: Name, I: Item<N>> Write<N, I> {
    /// About the bytes it takes in a frame, beside its tree: its name and
    /// item.
    pub fn weight(&self) -> u64 {
        self.item.weight(&self.name)
    }
}

/// The bytes that name one tree in a frame, with the writes of it: an array
/// of the writer (up to 9 bytes), the key (5) and the writes (1 byte, up to
/// 23 of them).
pub const TREE: u64 = 16;

/// About the bytes that `writes` take in a frame: each write, and each tree
/// once.
pub fn weight<N: Name, I: Item<N>>(writes: &[Write<N, I>]) -> u64 {
    let mut trees: Vec<(WorkerId, u32)> = writes.iter().map(|w| (w.writer, w.tree)).collect();
    trees.sort_unstable();
    trees.dedup();
    writes.iter().map(Write::weight).sum::<u64>() + TREE * trees.len() as u64
}

/// What happens to a worker that spreads writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input<N, I> {
    /// The trees of the view of now.
    View(RotatedTrees),
    /// A write of this worker, which its copy holds.
    Own(N, I),
    /// A write that came along the tree, and by which this worker's copy
    /// changed.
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
        let mut frame: Vec<Write<N, I>> = Vec::new();
        let mut weight = 0;
        while let Some(next) = self.writes.first_entry() {
            let w = next.get();
            let known = frame
                .iter()
                .any(|f| (f.writer, f.tree) == (w.writer, w.tree));
            weight += w.weight() + if known { 0 } else { TREE };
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
    /// This worker's writes that wait for its next frame, the oldest first.
    own: Vec<(N, I)>,
    /// Their weight.
    own_weight: u64,
    /// The children that its last frame has not left for yet.
    unsent: Vec<WorkerId>,
}

impl<N: Name, I: Item<N>> Spreader<N, I> {
    /// Worker `me`, in a view with these trees.
    pub fn new(me: WorkerId, trees: RotatedTrees, piece: u64) -> Self {
        Self {
            me,
            trees,
            piece,
            busy: BTreeMap::new(),
            own: Vec::new(),
            own_weight: 0,
            unsent: Vec::new(),
        }
    }

    /// The weight of all that waits.
    pub fn waiting(&self) -> u64 {
        self.busy.values().map(|q| q.weight).sum::<u64>() + self.own_weight
    }

    /// Sends `writes` to `to`, or lets them wait for that link.
    fn send(&mut self, to: WorkerId, writes: Vec<Write<N, I>>, out: &mut Vec<Output<N, I>>) {
        let Some(queue) = self.busy.get_mut(&to) else {
            self.busy.insert(to, Queue::new());
            out.push(Output::Send(to, writes));
            return;
        };
        for write in writes {
            queue.push(write);
        }
        if queue.weight > FRAMES * self.piece && queue.writes.len() > 1 {
            *queue = Queue::new();
            out.push(Output::Behind(to));
        }
    }

    /// Sends the writes that wait as one frame, along the tree of the first.
    fn send_own(&mut self, out: &mut Vec<Output<N, I>>) {
        let Some((name, item)) = self.own.first() else {
            return;
        };
        let tree = item.hash128(name) as u32;
        let writer = self.me;
        self.own_weight = 0;
        let writes: Vec<_> = std::mem::take(&mut self.own)
            .into_iter()
            .map(|(name, item)| Write {
                writer,
                tree,
                name,
                item,
            })
            .collect();
        self.unsent = self.trees.children(writer, u64::from(tree), writer);
        for to in self.unsent.clone() {
            self.send(to, writes.clone(), out);
        }
    }

    /// The link to `to` is free of the last frame: the writer may go on.
    fn left(&mut self, to: WorkerId, out: &mut Vec<Output<N, I>>) {
        self.unsent.retain(|w| *w != to);
        if self.unsent.is_empty() {
            self.send_own(out);
        }
    }
}

impl<N: Name, I: Item<N>> Machine for Spreader<N, I> {
    type Input = Input<N, I>;
    type Output = Output<N, I>;

    fn step(&mut self, input: Input<N, I>, out: &mut Vec<Output<N, I>>) {
        match input {
            Input::View(trees) => self.trees = trees,
            Input::Own(name, item) => {
                // A write of a name that waits joins it.
                if let Some((_, waits)) = self.own.iter_mut().find(|(n, _)| *n == name) {
                    self.own_weight -= waits.weight(&name);
                    waits.join(&item);
                    self.own_weight += waits.weight(&name);
                } else {
                    // What waits leaves first if this one would not fit.
                    let weight = item.weight(&name);
                    if TREE + self.own_weight + weight > self.piece {
                        self.send_own(out);
                    }
                    self.own_weight += weight;
                    self.own.push((name, item));
                }
                if self.unsent.is_empty() {
                    self.send_own(out);
                }
            }
            Input::New(write) => {
                for to in self
                    .trees
                    .children(write.writer, u64::from(write.tree), self.me)
                {
                    self.send(to, vec![write.clone()], out);
                }
            }
            Input::Sent(to) => {
                if let Some(queue) = self.busy.get_mut(&to) {
                    let frame = queue.take(self.piece);
                    if frame.is_empty() {
                        self.busy.remove(&to);
                    } else {
                        out.push(Output::Send(to, frame));
                    }
                }
                // Its last frame has surely left for this link once nothing
                // waits for it.
                if !self.busy.contains_key(&to) {
                    self.left(to, out);
                }
            }
            Input::Closed(to) => {
                self.busy.remove(&to);
                self.left(to, out);
            }
        }
    }
}

#[cfg(test)]
mod tests;
