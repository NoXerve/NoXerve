//! A content: items in the order of their names, in a tree that sums the
//! digests of every subtree.
//!
//! A search tree whose leaves hold up to [`MOST`] items each, and whose
//! inner nodes hold as many children, each with the [`Sum`] of what is
//! below it. So the digest of any range, and the names that cut it into
//! parts of equal count, take steps logarithmic in the size of the content,
//! and no item is hashed for them. A change sums up again along one path.

use std::hash::{Hash, Hasher};

use super::{Digest, Item, Name, Range};

/// The most items of a leaf, and the most children of an inner node.
const MOST: usize = 32;

/// A node with fewer than this joins a neighbour, except the root.
const LEAST: usize = 8;

/// What a subtree holds.
#[derive(Clone, Copy, Debug, Default)]
struct Sum {
    /// The digest, of the items that digests count.
    digest: Digest,
    /// All items.
    held: u64,
    /// The bytes all items take in messages.
    weight: u64,
}

impl Sum {
    fn plus(self, other: Self) -> Self {
        Self {
            digest: self.digest.plus(other.digest),
            held: self.held.wrapping_add(other.held),
            weight: self.weight.wrapping_add(other.weight),
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            digest: self.digest.minus(other.digest),
            held: self.held.wrapping_sub(other.held),
            weight: self.weight.wrapping_sub(other.weight),
        }
    }
}

#[derive(Clone, Debug)]
struct Entry<N, I> {
    name: N,
    item: I,
    /// The item's hash and weight, so that no range is hashed again. The
    /// hash is in two halves: they align to 8 bytes.
    hash: [u64; 2],
    weight: u64,
}

impl<N: Name, I: Item<N>> Entry<N, I> {
    fn new(name: N, item: I) -> Self {
        let (hash, weight) = (item.hash128(&name), item.weight(&name));
        Self {
            name,
            item,
            hash: [(hash >> 64) as u64, hash as u64],
            weight,
        }
    }

    fn sum(&self) -> Sum {
        let digest = if self.item.counts() {
            Digest {
                count: 1,
                length: self.weight,
                hash: u128::from(self.hash[0]) << 64 | u128::from(self.hash[1]),
            }
        } else {
            Digest::default()
        };
        Sum {
            digest,
            held: 1,
            weight: self.weight,
        }
    }
}

#[derive(Clone, Debug)]
struct Child<N, I> {
    /// No name below is less; the first child's counts for nothing.
    low: N,
    sum: Sum,
    node: Node<N, I>,
}

#[derive(Clone, Debug)]
enum Node<N, I> {
    Leaf(Vec<Entry<N, I>>),
    Inner(Vec<Child<N, I>>),
}

/// What a change did below a node: what its sum gains and loses.
#[derive(Default)]
struct Moved {
    gained: Sum,
    lost: Sum,
}

impl Moved {
    fn apply(&self, sum: Sum) -> Sum {
        sum.plus(self.gained).minus(self.lost)
    }
}

/// The child of `children` that `name` is below.
fn child_of<N: Name, I>(children: &[Child<N, I>], name: &N) -> usize {
    children[1..].partition_point(|c| c.low <= *name)
}

impl<N: Name, I: Item<N>> Node<N, I> {
    fn len(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Inner(children) => children.len(),
        }
    }

    fn sum(&self) -> Sum {
        match self {
            Node::Leaf(entries) => entries.iter().fold(Sum::default(), |s, e| s.plus(e.sum())),
            Node::Inner(children) => children.iter().fold(Sum::default(), |s, c| s.plus(c.sum)),
        }
    }

    /// Cuts an overfull node in two, and gives the second half.
    fn split(&mut self) -> Option<Child<N, I>> {
        if self.len() <= MOST {
            return None;
        }
        let half = self.len() / 2;
        let (low, node) = match self {
            Node::Leaf(entries) => {
                let rest = entries.split_off(half);
                (rest[0].name.clone(), Node::Leaf(rest))
            }
            Node::Inner(children) => {
                let rest = children.split_off(half);
                (rest[0].low.clone(), Node::Inner(rest))
            }
        };
        let sum = node.sum();
        Some(Child { low, sum, node })
    }

    /// Joins `item` into the entry of `name`. `None` if it changed nothing.
    fn join(&mut self, name: &N, item: &I) -> Option<Moved> {
        match self {
            Node::Leaf(entries) => match entries.binary_search_by(|e| e.name.cmp(name)) {
                Ok(at) => {
                    let mut joined = entries[at].item.clone();
                    if !joined.join(item) {
                        return None;
                    }
                    let lost = entries[at].sum();
                    entries[at] = Entry::new(name.clone(), joined);
                    let gained = entries[at].sum();
                    Some(Moved { gained, lost })
                }
                Err(at) => {
                    entries.insert(at, Entry::new(name.clone(), item.clone()));
                    Some(Moved {
                        gained: entries[at].sum(),
                        lost: Sum::default(),
                    })
                }
            },
            Node::Inner(children) => {
                let at = child_of(children, name);
                let moved = children[at].node.join(name, item)?;
                children[at].sum = moved.apply(children[at].sum);
                if let Some(half) = children[at].node.split() {
                    children[at].sum = children[at].sum.minus(half.sum);
                    children.insert(at + 1, half);
                }
                Some(moved)
            }
        }
    }

    /// Takes the entry of `name` out.
    fn remove(&mut self, name: &N) -> Option<(I, Moved)> {
        match self {
            Node::Leaf(entries) => {
                let at = entries.binary_search_by(|e| e.name.cmp(name)).ok()?;
                let e = entries.remove(at);
                let moved = Moved {
                    gained: Sum::default(),
                    lost: e.sum(),
                };
                Some((e.item, moved))
            }
            Node::Inner(children) => {
                let at = child_of(children, name);
                let (item, moved) = children[at].node.remove(name)?;
                children[at].sum = moved.apply(children[at].sum);
                if children[at].node.len() < LEAST {
                    // One of the two neighbours takes it in, and is cut in
                    // two again if that is too many.
                    let left = at.min(children.len() - 2);
                    let right = children.remove(left + 1);
                    let into = &mut children[left];
                    into.sum = into.sum.plus(right.sum);
                    match (&mut into.node, right.node) {
                        (Node::Leaf(a), Node::Leaf(b)) => a.extend(b),
                        (Node::Inner(a), Node::Inner(mut b)) => {
                            // It is no first child any more.
                            b[0].low = right.low;
                            a.extend(b);
                        }
                        _ => unreachable!("neighbours are at one height"),
                    }
                    if let Some(half) = into.node.split() {
                        into.sum = into.sum.minus(half.sum);
                        children.insert(left + 1, half);
                    }
                }
                Some((item, moved))
            }
        }
    }

    /// The sum of the names of this node from `from` on and before `to`.
    fn sum_in(&self, from: Option<&N>, to: Option<&N>) -> Sum {
        match self {
            Node::Leaf(entries) => {
                let start = from.map_or(0, |a| entries.partition_point(|e| e.name < *a));
                let end = to.map_or(entries.len(), |b| entries.partition_point(|e| e.name < *b));
                entries[start.min(end)..end]
                    .iter()
                    .fold(Sum::default(), |s, e| s.plus(e.sum()))
            }
            Node::Inner(children) => {
                let first = from.map_or(0, |a| child_of(children, a));
                let last = to.map_or(children.len() - 1, |b| child_of(children, b));
                if first > last {
                    return Sum::default();
                }
                // Only the first and the last can reach beyond the range.
                let part =
                    |at: usize| match (from.filter(|_| at == first), to.filter(|_| at == last)) {
                        (None, None) => children[at].sum,
                        (from, to) => children[at].node.sum_in(from, to),
                    };
                (first..=last).fold(Sum::default(), |s, at| s.plus(part(at)))
            }
        }
    }

    /// The name with `rank` names before it.
    fn nth(&self, mut rank: u64) -> Option<&N> {
        match self {
            Node::Leaf(entries) => entries.get(rank as usize).map(|e| &e.name),
            Node::Inner(children) => {
                for c in children {
                    if rank < c.sum.held {
                        return c.node.nth(rank);
                    }
                    rank -= c.sum.held;
                }
                None
            }
        }
    }
}

/// Items in the order of their names. A value of the product semilattice:
/// [`join`](Self::join) is its one change that only grows it.
#[derive(Clone, Debug)]
pub struct Content<N, I> {
    root: Node<N, I>,
    sum: Sum,
}

impl<N: Name, I: Item<N>> Default for Content<N, I> {
    fn default() -> Self {
        Self {
            root: Node::Leaf(Vec::new()),
            sum: Sum::default(),
        }
    }
}

impl<N: Name, I: Item<N>> PartialEq for Content<N, I> {
    /// Equal items: the shape of the tree says in which order they came.
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter(&Range::all()).eq(other.iter(&Range::all()))
    }
}

impl<N: Name, I: Item<N> + Eq> Eq for Content<N, I> {}

impl<N: Name + Hash, I: Item<N> + Hash> Hash for Content<N, I> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.sum.held.hash(state);
        for (name, item) in self.iter(&Range::all()) {
            name.hash(state);
            item.hash(state);
        }
    }
}

impl<N: Name, I: Item<N>> Extend<(N, I)> for Content<N, I> {
    fn extend<T: IntoIterator<Item = (N, I)>>(&mut self, items: T) {
        for (name, item) in items {
            self.join(&name, &item);
        }
    }
}

impl<N: Name, I: Item<N>> FromIterator<(N, I)> for Content<N, I> {
    fn from_iter<T: IntoIterator<Item = (N, I)>>(items: T) -> Self {
        let mut content = Self::default();
        content.extend(items);
        content
    }
}

impl<N: Name, I: Item<N>> Content<N, I> {
    /// No items.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many items it holds, those that digests leave out included.
    pub fn len(&self) -> u64 {
        self.sum.held
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.sum.held == 0
    }

    /// The item under `name`.
    pub fn get(&self, name: &N) -> Option<&I> {
        let mut node = &self.root;
        loop {
            match node {
                Node::Inner(children) => node = &children[child_of(children, name)].node,
                Node::Leaf(entries) => {
                    let at = entries.binary_search_by(|e| e.name.cmp(name)).ok()?;
                    return Some(&entries[at].item);
                }
            }
        }
    }

    /// Joins `item` into what it holds under `name`. Returns whether that
    /// changed anything.
    pub fn join(&mut self, name: &N, item: &I) -> bool {
        let Some(moved) = self.root.join(name, item) else {
            return false;
        };
        self.sum = moved.apply(self.sum);
        if let Some(half) = self.root.split() {
            let first = std::mem::replace(&mut self.root, Node::Leaf(Vec::new()));
            let first = Child {
                low: half.low.clone(),
                sum: self.sum.minus(half.sum),
                node: first,
            };
            self.root = Node::Inner(vec![first, half]);
        }
        true
    }

    /// Forgets the item under `name`. No join does that: it is for items
    /// that a copy need not keep.
    pub fn forget(&mut self, name: &N) -> Option<I> {
        let (item, moved) = self.root.remove(name)?;
        self.sum = moved.apply(self.sum);
        if let Node::Inner(children) = &mut self.root
            && children.len() == 1
        {
            self.root = children.remove(0).node;
        }
        Some(item)
    }

    fn sum(&self, r: &Range<N>) -> Sum {
        if r.from.is_none() && r.to.is_none() {
            return self.sum;
        }
        if r.is_empty() {
            return Sum::default();
        }
        self.root.sum_in(r.from.as_ref(), r.to.as_ref())
    }

    /// The digest of the items in `r`.
    pub fn digest(&self, r: &Range<N>) -> Digest {
        self.sum(r).digest
    }

    /// How many items it holds in `r`, and what they weigh, those that
    /// digests leave out included.
    pub fn size(&self, r: &Range<N>) -> (u64, u64) {
        let sum = self.sum(r);
        (sum.held, sum.weight)
    }

    /// The items in `r`, in the order of their names.
    pub fn iter<'a>(&'a self, r: &Range<N>) -> Iter<'a, N, I> {
        let mut iter = Iter {
            inner: Vec::new(),
            leaf: [].iter(),
            to: r.to.clone(),
        };
        iter.descend(&self.root, r.from.as_ref());
        iter
    }

    /// Cuts `r` into at most `parts` ranges that hold equally many items,
    /// give or take the last, each with its digest.
    pub fn cut(&self, r: &Range<N>, parts: usize) -> Vec<(Range<N>, Digest)> {
        let held = self.sum(r).held;
        let before = match &r.from {
            Some(a) => self.root.sum_in(None, Some(a)).held,
            None => 0,
        };
        let each = held.div_ceil(parts.max(1) as u64).max(1);
        let mut from = r.from.clone();
        let mut cut = Vec::new();
        for start in (each..held).step_by(each as usize) {
            let at = self.root.nth(before + start).cloned();
            cut.push(Range::new(std::mem::replace(&mut from, at.clone()), at));
        }
        cut.push(Range::new(from, r.to.clone()));
        cut.into_iter()
            .map(|part| {
                let digest = self.digest(&part);
                (part, digest)
            })
            .collect()
    }
}

/// The items of a range, from [`Content::iter`].
#[derive(Clone, Debug)]
pub struct Iter<'a, N, I> {
    /// The children still to visit, of each node on the way down.
    inner: Vec<std::slice::Iter<'a, Child<N, I>>>,
    leaf: std::slice::Iter<'a, Entry<N, I>>,
    to: Option<N>,
}

impl<'a, N: Name, I: Item<N>> Iter<'a, N, I> {
    /// Goes down to the leaf that holds `from`, or to the first.
    fn descend(&mut self, mut node: &'a Node<N, I>, from: Option<&N>) {
        loop {
            match node {
                Node::Inner(children) => {
                    let at = from.map_or(0, |a| child_of(children, a));
                    self.inner.push(children[at + 1..].iter());
                    node = &children[at].node;
                }
                Node::Leaf(entries) => {
                    let at = from.map_or(0, |a| entries.partition_point(|e| e.name < *a));
                    self.leaf = entries[at..].iter();
                    return;
                }
            }
        }
    }
}

impl<'a, N: Name, I: Item<N>> Iterator for Iter<'a, N, I> {
    type Item = (&'a N, &'a I);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(e) = self.leaf.next() {
                if self.to.as_ref().is_some_and(|b| e.name >= *b) {
                    self.inner.clear();
                    self.leaf = [].iter();
                    return None;
                }
                return Some((&e.name, &e.item));
            }
            match self.inner.last_mut()?.next() {
                Some(child) => self.descend(&child.node, None),
                None => {
                    self.inner.pop();
                }
            }
        }
    }
}

impl<N, I> Content<N, I> {
    /// What the tree adds to each item, in bytes, beside its name: the hash
    /// and the weight. The sums and names of the inner nodes add the size
    /// of one child for each 16 to 32 items.
    pub const ADDED: usize = std::mem::size_of::<Entry<(), ()>>();

    /// The size of a child of an inner node, in bytes, without what its
    /// name keeps elsewhere.
    pub const CHILD: usize = std::mem::size_of::<Child<N, I>>();
}
