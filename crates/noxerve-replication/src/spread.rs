//! Spreading: one write goes to every copy of a content once, along a tree
//! that each worker works out for itself
//! ([`RotatedTrees`](noxerve_placement::fanout::rotated::RotatedTrees)).
//! What a worker misses, [`reconcile`](crate::reconcile) brings.
//!
//! # The rule
//!
//! A worker sends on its own writes ([`Input::Own`]), and a write that came
//! along the tree if its copy changed by it ([`Input::New`]). It sends
//! nothing on that came by an exchange. A write that came along the tree
//! and that its copy held already, exactly, came to it by an exchange too,
//! as one tree brings a write to a worker once: it tells its children in
//! that tree that they may lack it ([`Input::Had`]), and they compare.
//!
//! **One tree for each frame of a writer.** The writes that leave their
//! writer in one frame share one tree, named in each of them: the tree of
//! the first one's hash. So the writes that waited for the writer's last
//! frame leave together, to its one child, where one tree for each write
//! would send each of them alone. The next frame takes another tree, and the
//! load spreads over frames as it did over writes. A writer sends its next
//! frame once the last one has left, or once a piece waits.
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
//! is dropped.
//!
//! **What waits is bounded,** for all links of a worker together: no more
//! than [`FRAMES`] frames' worth, two for each child that a worker has in
//! one tree at most. Beyond that, all that waits for the link with the most
//! is dropped, so a slow link or a slow worker costs a constant memory,
//! however many children it has across trees.
//!
//! **What was dropped is caught up along the same trees.** The worker
//! tells the child of the link that it missed the writes of those trees
//! ([`Output::Missed`]), a message of a few bytes beside the frames. The
//! child compares its copy with the worker's ([`Output::Behind`] gives the
//! comparison as its copy takes it), again if it missed more meanwhile,
//! and once that has run to its end ([`Input::Caught`]) tells its own
//! children in those trees, which compare with it. So the whole subtree
//! below the link learns that it is behind, each worker compares once, with
//! its parent, after the parent caught up, and no worker is asked by more
//! than its children. A link that closes meanwhile ends nothing: the copy
//! compares again once it may. A comparison that ends unfinished
//! ([`Input::Ended`]) is asked again at the next event that may let it run:
//! a notice from that worker, or a new view. If the worker it compares with
//! leaves the view, it compares with the writers of those trees instead,
//! and for a writer that left as well, with the nearest worker still in
//! the view above the one that left, in that tree of the view before,
//! which passed those writes on to it.
//!
//! **Only within one view.** A notice names the epoch of the sender's
//! view. The trees of two views differ, so between workers whose views
//! differ a tree may come back to where it was, and notices could go round
//! for as long as the views differ. A worker told of trees of another view
//! than its own compares with the sender all the same, but tells nobody of
//! them.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_placement::fanout::rotated::{INNER, RotatedTrees};

use crate::reconcile::{self, Range};

use crate::reconcile::{Item, Name};

/// The comparison that [`Output::Behind`] gives: of all names, with a copy
/// known to hold writes that this one lacks.
fn behind<N: Name, I: Item<N>>(with: WorkerId) -> Output<N, I> {
    Output::Behind(reconcile::Input::Compare {
        with,
        range: Range::all(),
        differs: true,
    })
}

/// How many frames of writes may wait for all links of a worker together:
/// two for each child that it has in one tree at most, so that a frame
/// passed on to all of them waits, with the one before it.
pub const FRAMES: u64 = 2 * INNER as u64;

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
    /// The trees of the view of now. A comparison with a worker that left
    /// it goes to the writers of the trees it was for.
    View(RotatedTrees),
    /// A write of this worker, which its copy holds.
    Own(N, I),
    /// A write that came along the tree, and by which this worker's copy
    /// changed.
    New(Write<N, I>),
    /// Writes of these trees came along them, and this worker's copy held
    /// them already, exactly: it took them by an exchange, and its children
    /// in those trees may lack them.
    Had(Vec<Tree>),
    /// The last frame for this worker has left.
    Sent(WorkerId),
    /// The link to this worker closed, or the worker left the view. What
    /// waited for it is dropped; a comparison with it goes on (see
    /// [`Input::View`] for a worker that left).
    Closed(WorkerId),
    /// This worker dropped writes of these trees of the view of this epoch,
    /// or knows that they did not reach this one: this one and all below
    /// it in those trees miss them.
    Missed(WorkerId, u64, Vec<Tree>),
    /// The comparisons with this worker that [`Output::Behind`] asked for
    /// ran to their end: its copy's `Compared` with `completed`.
    Caught(WorkerId),
    /// They ended unfinished: its copy's `Compared` without `completed`,
    /// as that worker left the view, was passed by a later start of itself,
    /// or was not in the copy's view. If it is in this view, they are asked
    /// again at the next notice from it or the next view; if not, they go
    /// to the workers that hold those writes, as for [`Input::View`].
    Ended(WorkerId),
}

/// A tree: its writer, and what turns it.
pub type Tree = (WorkerId, u32);

/// What it asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output<N, I> {
    /// Sends these writes to a worker, in one frame. [`Input::Sent`] says
    /// that it has left.
    Send(WorkerId, Vec<Write<N, I>>),
    /// Tells this worker that it missed writes of these trees of the view
    /// of this epoch: [`Input::Missed`] there. A message of its own, which
    /// waits for no frame.
    Missed(WorkerId, u64, Vec<Tree>),
    /// This worker's copy misses writes that another worker's holds: this
    /// is the input for the copy, a comparison of all names with that
    /// worker, known to differ. [`Input::Caught`] follows once it ran to
    /// its end.
    Behind(reconcile::Input<N, I>),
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
    /// Per worker whose copy this one's is to be compared with, what for.
    catching: BTreeMap<WorkerId, Catching>,
}

/// A comparison that this worker's copy is to run with another's.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Catching {
    /// The trees in which this worker missed writes that the other holds:
    /// its children in them are told once it caught up.
    trees: BTreeSet<Tree>,
    /// It is asked for, and has not ended.
    asked: bool,
    /// This worker missed more since it was asked for, which then takes
    /// another one.
    again: bool,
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
            catching: BTreeMap::new(),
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
        // Beyond the bound, the link with the most waiting loses all of it.
        while self.waiting() > FRAMES * self.piece {
            let waits = self.busy.iter().filter(|(_, q)| q.weight > 0);
            let most = waits.max_by_key(|(w, q)| (q.weight, std::cmp::Reverse(**w)));
            let Some(to) = most.map(|(w, _)| *w) else {
                break;
            };
            let dropped = std::mem::replace(self.busy.get_mut(&to).expect("busy"), Queue::new());
            let trees: BTreeSet<Tree> = dropped
                .writes
                .values()
                .map(|w| (w.writer, w.tree))
                .collect();
            let epoch = self.trees.epoch();
            out.push(Output::Missed(to, epoch, trees.into_iter().collect()));
        }
    }

    /// Tells the children in `trees` that they missed writes of them.
    fn tell(&mut self, trees: BTreeSet<Tree>, out: &mut Vec<Output<N, I>>) {
        let mut children: BTreeMap<WorkerId, Vec<Tree>> = BTreeMap::new();
        for (writer, tree) in trees {
            for child in self.trees.children(writer, u64::from(tree), self.me) {
                children.entry(child).or_default().push((writer, tree));
            }
        }
        let epoch = self.trees.epoch();
        for (child, trees) in children {
            out.push(Output::Missed(child, epoch, trees));
        }
    }

    /// Compares with `from`, which holds writes of `trees` that this worker
    /// lacks: again if it compares with it already.
    fn catch(&mut self, from: WorkerId, trees: BTreeSet<Tree>, out: &mut Vec<Output<N, I>>) {
        let entry = self.catching.entry(from).or_insert_with(|| Catching {
            trees: BTreeSet::new(),
            asked: false,
            again: false,
        });
        entry.trees.extend(trees);
        if entry.asked {
            entry.again = true;
        } else {
            entry.asked = true;
            out.push(behind(from));
        }
    }

    /// `from` left the view: what was to be compared with it goes to the
    /// writers of its trees. For a writer that left as well, it goes to
    /// the nearest worker above `from` in that tree of the view `before`
    /// that is still here, which passed those writes on to it; failing
    /// that, to this worker's parent in that tree under this view.
    fn retarget(
        &mut self,
        from: WorkerId,
        before: Option<&RotatedTrees>,
        out: &mut Vec<Output<N, I>>,
    ) {
        let Some(catching) = self.catching.remove(&from) else {
            return;
        };
        let mut by: BTreeMap<WorkerId, BTreeSet<Tree>> = BTreeMap::new();
        let mut own = BTreeSet::new();
        for (writer, tree) in catching.trees {
            let key = u64::from(tree);
            let holder = if writer == self.me {
                own.insert((writer, tree));
                continue;
            } else if self.trees.contains(writer) {
                Some(writer)
            } else {
                let above = before.and_then(|b| self.above(b, writer, key, from));
                above.or_else(|| self.trees.parent(writer, key, self.me))
            };
            if let Some(holder) = holder {
                by.entry(holder).or_default().insert((writer, tree));
            }
        }
        if !own.is_empty() {
            self.tell(own, out);
        }
        for (holder, trees) in by {
            self.catch(holder, trees, out);
        }
    }

    /// The nearest worker above `member` in the tree of `writer` and `key`
    /// of `trees` that is in this view, other than this worker. At most as
    /// many steps as the tree is deep.
    fn above(
        &self,
        trees: &RotatedTrees,
        writer: WorkerId,
        key: u64,
        member: WorkerId,
    ) -> Option<WorkerId> {
        let mut at = member;
        while let Some(parent) = trees.parent(writer, key, at) {
            if parent != self.me && self.trees.contains(parent) {
                return Some(parent);
            }
            at = parent;
        }
        None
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
            Input::View(trees) => {
                let before = std::mem::replace(&mut self.trees, trees);
                // Who left can't be compared with; a comparison that ended
                // unfinished with one that is here is asked again.
                let all: Vec<WorkerId> = self.catching.keys().copied().collect();
                for from in all {
                    if !self.trees.contains(from) {
                        self.retarget(from, Some(&before), out);
                    } else if let Some(c) = self.catching.get_mut(&from)
                        && !c.asked
                    {
                        c.asked = true;
                        out.push(behind(from));
                    }
                }
            }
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
            Input::Missed(from, epoch, trees) => {
                // Trees of another view are not this one's to tell of.
                let own = epoch == self.trees.epoch();
                let trees = if own {
                    trees.into_iter().collect()
                } else {
                    BTreeSet::new()
                };
                self.catch(from, trees, out);
            }
            Input::Had(trees) => self.tell(trees.into_iter().collect(), out),
            Input::Caught(from) => match self.catching.remove(&from) {
                Some(mut c) if c.again => {
                    (c.asked, c.again) = (true, false);
                    self.catching.insert(from, c);
                    out.push(behind(from));
                }
                Some(c) => self.tell(c.trees, out),
                None => {}
            },
            Input::Ended(from) => {
                if !self.trees.contains(from) {
                    self.retarget(from, None, out);
                } else if let Some(c) = self.catching.get_mut(&from) {
                    // Asked again at the next event that may let it run, not
                    // at once: the copy's view may lack this worker for a
                    // step, and would end it at once again.
                    (c.asked, c.again) = (false, false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
