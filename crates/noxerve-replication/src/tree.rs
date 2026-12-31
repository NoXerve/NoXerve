//! A digest tree: a set of keys whose digest changes in `O(log n)` as a
//! key comes or goes, and two copies of which find where they differ by
//! asking about ranges, each answer exact.
//!
//! # The tree
//!
//! Each key has a **path**, 256 bits of BLAKE3 of the key in the tree's
//! context. The keys of a set form the crit-bit tree of their paths: a key
//! alone is a leaf, and two or more keys are a node at the first bit where
//! their paths differ, whose two halves are the keys with that bit clear
//! and set. So a set has one tree, whatever order its keys came in.
//!
//! The digest of a leaf hashes its key, that of a node its bit, the path
//! above that bit and the digests of its halves, and the empty set has a
//! digest of its own. Each is the first 16 bytes of BLAKE3 in key
//! derivation mode with the tree's context, so two sets with one digest
//! are the same set unless BLAKE3 has a collision. Nothing is added or
//! XORed: no choice of keys makes two sets agree.
//!
//! # Ranges
//!
//! A [`Prefix`] is the first bits of a path, and its range is every key
//! whose path begins with them. The digest of a range is that of the
//! smallest subtree that holds every key of the range: the empty digest,
//! a leaf, or a node. Asked about a range ([`Tree::part`]), a copy names
//! its keys if they are few, and the node's bit, path and the digests of
//! its two halves otherwise.
//!
//! # A fetch
//!
//! A copy that was told a digest of another's set, and holds a different
//! set, learns every key of that set that it lacks with a [`Fetch`]. It
//! asks about the whole range first, and then about each half whose digest
//! differs from its own digest of that half. Each answer is checked
//! against the digest that the answer before it gave, up to the digest the
//! copy was told: a copy whose set changed since gives answers that do not
//! check, and the fetch says so. A fetch of a set that differs in `d` keys
//! from the copy's own asks about at most `O(d)` ranges in each of about
//! `log n` exchanges, and every answer weighs `O(1)` digests or a few keys.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::sync::Arc;

/// The digest of a set, or of one range of it.
pub type Digest = [u8; 16];

/// The bits of a path.
pub const PATH_BITS: u16 = 256;

/// A key of a tree: anything with one encoding.
pub trait Key: Clone + Ord + Debug {
    /// The bytes that stand for the key: two keys with the same bytes are
    /// the same key.
    fn bytes(&self) -> Vec<u8>;
}

impl Key for u64 {
    fn bytes(&self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}

impl Key for (u64, u64) {
    fn bytes(&self) -> Vec<u8> {
        [self.0.to_be_bytes(), self.1.to_be_bytes()].concat()
    }
}

/// The first `bits` bits of a path: the range of every key whose path
/// begins with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prefix {
    bits: u16,
    path: [u8; 32],
}

impl Prefix {
    /// Every key.
    pub const ALL: Prefix = Prefix {
        bits: 0,
        path: [0; 32],
    };

    /// The first `bits` bits of `path`, the rest cleared; `None` past the
    /// end of a path.
    pub fn of(path: &[u8; 32], bits: u16) -> Option<Self> {
        if bits > PATH_BITS {
            return None;
        }
        let mut p = [0; 32];
        let whole = usize::from(bits / 8);
        p[..whole].copy_from_slice(&path[..whole]);
        let rest = bits % 8;
        if rest > 0 {
            p[whole] = path[whole] & (0xff << (8 - rest));
        }
        Some(Self { bits, path: p })
    }

    /// The prefix that `bytes` give, as [`bytes`](Self::bytes) wrote it:
    /// `None` unless they are as many as its bits need and the bits past
    /// them are clear.
    pub fn from_bytes(bits: u16, bytes: &[u8]) -> Option<Self> {
        let len = usize::from(bits).div_ceil(8);
        if bits > PATH_BITS || bytes.len() != len {
            return None;
        }
        let mut path = [0; 32];
        path[..len].copy_from_slice(bytes);
        let p = Self::of(&path, bits)?;
        (p.path == path).then_some(p)
    }

    /// How many bits it has.
    pub fn bits(&self) -> u16 {
        self.bits
    }

    /// Its bits, in as many bytes as they need.
    pub fn bytes(&self) -> &[u8] {
        &self.path[..usize::from(self.bits).div_ceil(8)]
    }

    /// Whether `path` begins with it.
    pub fn holds(&self, path: &[u8; 32]) -> bool {
        first_difference(&self.path, path).is_none_or(|bit| bit >= self.bits)
    }

    /// Its range's half whose next bit is `side`; `None` for a whole path.
    pub fn half(&self, side: usize) -> Option<Self> {
        if self.bits >= PATH_BITS {
            return None;
        }
        let mut path = self.path;
        if side == 1 {
            path[usize::from(self.bits / 8)] |= 0x80 >> (self.bits % 8);
        }
        Some(Self {
            bits: self.bits + 1,
            path,
        })
    }

    /// Whether `other` begins with it.
    fn begins(&self, other: &Prefix) -> bool {
        other.bits >= self.bits && self.holds(&other.path)
    }
}

/// What a copy says of one range of its set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part<K> {
    /// Its keys there, every one of them.
    Keys(Vec<K>),
    /// Its keys there are many: the smallest subtree that holds them is a
    /// node, at the bit after `common`, whose halves have these digests.
    Split {
        /// The bits that every key of the subtree shares.
        common: Prefix,
        /// The digests of the halves, the one whose next bit is clear
        /// first.
        halves: [Digest; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Node<K> {
    Leaf {
        key: K,
        path: [u8; 32],
        digest: Digest,
    },
    Inner {
        /// The bit at which its halves differ.
        bit: u16,
        /// The path of its first key.
        path: [u8; 32],
        keys: usize,
        digest: Digest,
        halves: [Arc<Node<K>>; 2],
    },
}

impl<K: Key> Node<K> {
    fn path(&self) -> &[u8; 32] {
        match self {
            Node::Leaf { path, .. } | Node::Inner { path, .. } => path,
        }
    }

    fn digest(&self) -> Digest {
        match self {
            Node::Leaf { digest, .. } | Node::Inner { digest, .. } => *digest,
        }
    }

    fn keys(&self) -> usize {
        match self {
            Node::Leaf { .. } => 1,
            Node::Inner { keys, .. } => *keys,
        }
    }

    fn collect(&self, into: &mut Vec<K>) {
        match self {
            Node::Leaf { key, .. } => into.push(key.clone()),
            Node::Inner { halves, .. } => halves.iter().for_each(|h| h.collect(into)),
        }
    }
}

/// A set of keys and its digests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tree<K> {
    context: &'static str,
    root: Option<Arc<Node<K>>>,
}

impl<K: Key> Tree<K> {
    /// The empty set, whose digests are taken in `context`.
    pub fn new(context: &'static str) -> Self {
        Self {
            context,
            root: None,
        }
    }

    /// The set of `keys`.
    pub fn of(context: &'static str, keys: impl IntoIterator<Item = K>) -> Self {
        let mut tree = Self::new(context);
        for key in keys {
            tree.insert(key);
        }
        tree
    }

    /// How many keys it holds.
    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |r| r.keys())
    }

    /// Whether it holds no key.
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// The digest of the whole set.
    pub fn digest(&self) -> Digest {
        self.root
            .as_ref()
            .map_or_else(|| empty(self.context), |r| r.digest())
    }

    /// The path of `key`.
    pub fn path(&self, key: &K) -> [u8; 32] {
        let mut h = blake3::Hasher::new_derive_key(self.context);
        h.update(&[PATH]);
        h.update(&key.bytes());
        *h.finalize().as_bytes()
    }

    /// Whether it holds `key`.
    pub fn contains(&self, key: &K) -> bool {
        let path = self.path(key);
        let mut node = self.root.as_deref();
        while let Some(n) = node {
            match n {
                Node::Leaf { key: k, .. } => return k == key,
                Node::Inner { bit, halves, .. } => node = Some(&halves[bit_at(&path, *bit)]),
            }
        }
        false
    }

    /// Adds `key`; whether it was not there.
    pub fn insert(&mut self, key: K) -> bool {
        let path = self.path(&key);
        let leaf = Arc::new(leaf(self.context, key, path));
        match &self.root {
            None => {
                self.root = Some(leaf);
                true
            }
            Some(root) => match insert(self.context, root, leaf) {
                Some(new) => {
                    self.root = Some(new);
                    true
                }
                None => false,
            },
        }
    }

    /// The set with `key` too, sharing all but `O(log n)` nodes with this
    /// one.
    pub fn with(&self, key: K) -> Self {
        let mut tree = self.clone();
        tree.insert(key);
        tree
    }

    /// How many nodes `trees` hold that `base` does not, each counted once
    /// however many of them hold it: what keeping them beside `base` costs.
    /// A copy shares every node; a copy that `base` moved on from since
    /// holds only the nodes that the changes rebuilt.
    pub fn nodes_beside<'a>(trees: impl IntoIterator<Item = &'a Tree<K>>, base: &Tree<K>) -> usize
    where
        K: 'a,
    {
        fn walk<K>(node: &Arc<Node<K>>, skip: &BTreeSet<usize>, seen: &mut BTreeSet<usize>) {
            let at = Arc::as_ptr(node) as usize;
            if skip.contains(&at) || !seen.insert(at) {
                return;
            }
            if let Node::Inner { halves, .. } = &**node {
                halves.iter().for_each(|h| walk(h, skip, seen));
            }
        }
        let mut shared = BTreeSet::new();
        if let Some(root) = &base.root {
            walk(root, &BTreeSet::new(), &mut shared);
        }
        let mut beside = BTreeSet::new();
        for tree in trees {
            if let Some(root) = &tree.root {
                walk(root, &shared, &mut beside);
            }
        }
        beside.len()
    }

    /// The bytes one node takes, with the counts of its `Arc`.
    pub fn node_bytes() -> usize {
        std::mem::size_of::<Node<K>>() + 2 * std::mem::size_of::<usize>()
    }

    /// Removes `key`; whether it was there.
    pub fn remove(&mut self, key: &K) -> bool {
        let path = self.path(key);
        let Some(root) = &self.root else {
            return false;
        };
        match remove(self.context, root, &path) {
            Some(new) => {
                self.root = new;
                true
            }
            None => false,
        }
    }

    /// Every key, in the order of their paths.
    pub fn keys(&self) -> Vec<K> {
        let mut keys = Vec::with_capacity(self.len());
        if let Some(r) = &self.root {
            r.collect(&mut keys);
        }
        keys
    }

    /// The smallest subtree that holds every key of `range`.
    fn find(&self, range: &Prefix) -> Option<&Node<K>> {
        let mut node = self.root.as_deref()?;
        loop {
            match node {
                // The keys of a node share the bits before its own, and
                // the range goes on into one half.
                Node::Inner {
                    bit, path, halves, ..
                } if *bit < range.bits => {
                    if first_difference(path, &range.path).is_some_and(|d| d < *bit) {
                        return None;
                    }
                    node = &halves[bit_at(&range.path, *bit)];
                }
                // Every key of the rest shares the range's bits, or none.
                _ => return range.holds(node.path()).then_some(node),
            }
        }
    }

    /// The digest of the keys of `range`.
    pub fn digest_of(&self, range: &Prefix) -> Digest {
        self.find(range)
            .map_or_else(|| empty(self.context), |n| n.digest())
    }

    /// What this copy says of `range`: its keys there if at most `few`,
    /// else the split of their subtree.
    pub fn part(&self, range: &Prefix, few: usize) -> Part<K> {
        match self.find(range) {
            Some(Node::Inner {
                bit, path, halves, ..
            }) if halves[0].keys() + halves[1].keys() > few => Part::Split {
                common: Prefix::of(path, *bit).expect("a bit within the path"),
                halves: [halves[0].digest(), halves[1].digest()],
            },
            Some(node) => {
                let mut keys = Vec::new();
                node.collect(&mut keys);
                Part::Keys(keys)
            }
            None => Part::Keys(Vec::new()),
        }
    }
}

const LEAF: u8 = 0;
const NODE: u8 = 1;
const EMPTY: u8 = 2;
const PATH: u8 = 3;

fn short(h: &blake3::Hasher) -> Digest {
    let mut out = [0; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

fn empty(context: &str) -> Digest {
    let mut h = blake3::Hasher::new_derive_key(context);
    h.update(&[EMPTY]);
    short(&h)
}

fn leaf<K: Key>(context: &str, key: K, path: [u8; 32]) -> Node<K> {
    let mut h = blake3::Hasher::new_derive_key(context);
    h.update(&[LEAF]);
    h.update(&key.bytes());
    Node::Leaf {
        digest: short(&h),
        key,
        path,
    }
}

/// The digest of a node at `common`'s next bit with halves `halves`.
fn node_digest(context: &str, common: &Prefix, halves: &[Digest; 2]) -> Digest {
    let mut h = blake3::Hasher::new_derive_key(context);
    h.update(&[NODE]);
    h.update(&common.bits.to_be_bytes());
    h.update(common.bytes());
    h.update(&halves[0]);
    h.update(&halves[1]);
    short(&h)
}

fn inner<K: Key>(context: &str, bit: u16, halves: [Arc<Node<K>>; 2]) -> Arc<Node<K>> {
    let path = *halves[0].path();
    let common = Prefix::of(&path, bit).expect("a bit within the path");
    let digest = node_digest(context, &common, &[halves[0].digest(), halves[1].digest()]);
    Arc::new(Node::Inner {
        bit,
        path,
        keys: halves[0].keys() + halves[1].keys(),
        digest,
        halves,
    })
}

/// The node of `a` and `b`, whose paths first differ at `bit`.
fn join<K: Key>(context: &str, bit: u16, a: Arc<Node<K>>, b: Arc<Node<K>>) -> Arc<Node<K>> {
    match bit_at(a.path(), bit) {
        0 => inner(context, bit, [a, b]),
        _ => inner(context, bit, [b, a]),
    }
}

/// `node` with `leaf`; `None` if it holds that path already.
fn insert<K: Key>(context: &str, node: &Arc<Node<K>>, leaf: Arc<Node<K>>) -> Option<Arc<Node<K>>> {
    let path = *leaf.path();
    let differ = first_difference(node.path(), &path)?;
    match &**node {
        Node::Inner { bit, halves, .. } if differ >= *bit => {
            let side = bit_at(&path, *bit);
            let half = insert(context, &halves[side], leaf)?;
            let mut halves = halves.clone();
            halves[side] = half;
            Some(inner(context, *bit, halves))
        }
        _ => Some(join(context, differ, node.clone(), leaf)),
    }
}

/// `node` without the key of `path`, `Some(None)` if nothing is left;
/// `None` if it does not hold it.
fn remove<K: Key>(
    context: &str,
    node: &Arc<Node<K>>,
    path: &[u8; 32],
) -> Option<Option<Arc<Node<K>>>> {
    match &**node {
        Node::Leaf { path: p, .. } => (p == path).then_some(None),
        Node::Inner {
            bit,
            path: first,
            halves,
            ..
        } => {
            if first_difference(first, path).is_some_and(|d| d < *bit) {
                return None;
            }
            let side = bit_at(path, *bit);
            Some(Some(match remove(context, &halves[side], path)? {
                None => halves[1 - side].clone(),
                Some(half) => {
                    let mut halves = halves.clone();
                    halves[side] = half;
                    inner(context, *bit, halves)
                }
            }))
        }
    }
}

/// The bit of `path` at `bit`, 0 or 1.
fn bit_at(path: &[u8; 32], bit: u16) -> usize {
    usize::from((path[usize::from(bit / 8)] >> (7 - bit % 8)) & 1)
}

/// The first bit at which `a` and `b` differ; `None` if they are equal.
fn first_difference(a: &[u8; 32], b: &[u8; 32]) -> Option<u16> {
    let at = (0..32).find(|&i| a[i] != b[i])?;
    let bit = (a[at] ^ b[at]).leading_zeros() as u16;
    Some(at as u16 * 8 + bit)
}

/// An answer of a [`Fetch`] that does not check against the digest the
/// answer before it gave: the other copy's set is another by now, or the
/// answer is not one of a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed;

/// How a copy learns the keys of another's set that it lacks, told only
/// the digest of that set.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fetch {
    context: &'static str,
    /// The ranges whose keys it still has to learn, with the digest each
    /// has in the other copy's set.
    due: BTreeMap<Prefix, Digest>,
    /// Of those, the ones asked about and not answered.
    asked: BTreeSet<Prefix>,
}

impl Fetch {
    /// The fetch of the set whose digest is `digest`; `None` if `own`
    /// is that set.
    pub fn new<K: Key>(digest: Digest, own: &Tree<K>) -> Option<Self> {
        (own.digest() != digest).then(|| Self {
            context: own.context,
            due: BTreeMap::from([(Prefix::ALL, digest)]),
            asked: BTreeSet::new(),
        })
    }

    /// Whether it has learned every key it lacked.
    pub fn is_done(&self) -> bool {
        self.due.is_empty()
    }

    /// The ranges to ask about now: those not asked yet.
    pub fn asks(&mut self) -> Vec<Prefix> {
        let new: Vec<Prefix> = (self.due.keys())
            .filter(|p| !self.asked.contains(p))
            .copied()
            .collect();
        self.asked.extend(&new);
        new
    }

    /// Every range still due, asked about or not.
    pub fn due(&self) -> Vec<Prefix> {
        self.due.keys().copied().collect()
    }

    /// Forgets which ranges were asked about, as the answers will not
    /// come: [`asks`](Self::asks) names them all again.
    pub fn again(&mut self) {
        self.asked.clear();
    }

    /// Takes the answer `part` about `range`, as `own` is now. Returns the
    /// keys it named, which the copy takes in before it takes the next
    /// answer; an answer about a range not due changes nothing.
    pub fn take<K: Key>(
        &mut self,
        own: &Tree<K>,
        range: Prefix,
        part: Part<K>,
    ) -> Result<Vec<K>, Changed> {
        let Some(&due) = self.due.get(&range) else {
            return Ok(Vec::new());
        };
        match part {
            Part::Keys(keys) => {
                let tree = Tree::of(self.context, keys.iter().cloned());
                let within = keys.iter().all(|k| range.holds(&tree.path(k)));
                if !within || tree.len() != keys.len() || tree.digest() != due {
                    return Err(Changed);
                }
                self.done(&range);
                Ok(keys)
            }
            Part::Split { common, halves } => {
                let fits = range.begins(&common) && common.bits < PATH_BITS;
                if !fits || node_digest(self.context, &common, &halves) != due {
                    return Err(Changed);
                }
                self.done(&range);
                for (side, digest) in halves.into_iter().enumerate() {
                    let half = common.half(side).expect("a bit within the path");
                    if own.digest_of(&half) != digest {
                        self.due.insert(half, digest);
                    }
                }
                Ok(Vec::new())
            }
        }
    }

    fn done(&mut self, range: &Prefix) {
        self.due.remove(range);
        self.asked.remove(range);
    }
}

#[cfg(test)]
mod tests;
