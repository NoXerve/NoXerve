//! Broadcast trees, computed instead of negotiated.
//!
//! A broadcast to a large group cannot go out as one direct send per
//! member: the sender's uplink would carry every copy. Instead each message
//! travels down a tree rooted at its sender, and every member forwards it to
//! at most `fanout` children. Nobody builds or announces the tree: every
//! member computes it from inputs it already has (the [`GroupSalt`], the
//! [`View`], the sender and a message key), so every member that holds the
//! same view derives the same tree and knows its own children without a
//! message.
//!
//! # How the tree is computed
//!
//! 1. **Rank.** Every member other than the sender gets a pseudo-random
//!    score for this message, a rendezvous (highest-random-weight) score keyed
//!    by `(sender, key)`. Members are ordered by score, highest first, ties
//!    broken by id. The sender is placed first.
//! 2. **Lay out.** The order is read as an implicit `fanout`-ary heap: the
//!    member at position `i` has the members at positions
//!    `fanout * i + 1 ..= fanout * i + fanout` as its children.
//!
//! Because the score depends on the message key, each message gets an
//! independent, uniformly random tree. A member is an inner (forwarding) node
//! for about one message in `fanout`, so over many messages forwarding load
//! spreads evenly, as in SplitStream's use of many trees, without building
//! any of them by negotiation.
//!
//! Hashing every member for every message would cost one keyed hash per
//! member per message. A [`FanoutPlan`] therefore hashes each member once
//! per view, and a message costs one keyed hash plus one 128-bit multiply per
//! member. The scores are still unpredictable without the salt.
//!
//! # Guarantees
//!
//! For a plan over view `V` and any sender, key and `fanout >= 1`:
//!
//! - **Same tree everywhere.** The tree is a pure function of the salt, the
//!   view's members, the sender, the key and the fan-out.
//! - **Exactly once.** Every member of `V`, and the sender, appears in the
//!   tree exactly once; the sender is the root, and every other member has
//!   exactly one parent. A sender outside `V` is still the root.
//! - **Bounded fan-out.** No member has more than `fanout` children.
//! - **Bounded depth.** Without clusters, the depth is the smallest `d` with
//!   `1 + f + ... + f^d >= n`, about `log_f(n)`. [`FanoutTree::depth_bound`]
//!   gives the bound with clusters.
//! - **Cost.** Building a tree is `O(n log n)`, from one sort; a tree can be
//!   cached per `(view epoch, sender, key)`.
//!
//! # Clusters
//!
//! A plan made with [`FanoutPlan::with_clusters`] prefers edges inside a cluster.
//! For each cluster, the highest-ranked member is its *head*. The heads form a
//! small tree of their own, rooted at the sender, with fan-out
//! `ceil(fanout / 2)`; each head then roots a heap over the rest of its cluster,
//! using the slots it has left. A message therefore crosses between clusters
//! exactly once per cluster other than the sender's, which is the least
//! possible, and every guarantee above still holds. The head of a cluster
//! changes with the key, so the cross-cluster work rotates too.

use crate::rank::Scorer;
use crate::{GroupSalt, View, WorkerId};
use std::collections::BTreeMap;
use std::sync::Arc;

pub mod relay;
pub mod rotated;

const MEMBER_DOMAIN: &[u8] = b"noxerve fanout member";
const MESSAGE_DOMAIN: &[u8] = b"noxerve fanout message";

/// Everything a view contributes to its broadcast trees, computed once per
/// view: each member's hash and, optionally, its cluster.
///
/// Cloning is cheap; clones share the same data.
#[derive(Clone, Debug)]
pub struct FanoutPlan(Arc<PlanData>);

#[derive(Debug)]
struct PlanData {
    salt: GroupSalt,
    epoch: u64,
    /// The view's members, sorted.
    members: Vec<WorkerId>,
    /// Per member, two 64-bit words of its keyed hash.
    bases: Vec<(u64, u64)>,
    /// Per member, its cluster group. All zero without clusters.
    groups: Vec<u32>,
    /// Number of cluster groups (1 without clusters).
    group_count: u32,
    /// Whether the plan was made with clusters.
    clustered: bool,
}

impl FanoutPlan {
    /// A plan over `view` that ignores clusters.
    pub fn new(salt: &GroupSalt, view: &View) -> Self {
        let n = view.members().len();
        Self::build(salt, view, vec![0; n], 1, false)
    }

    /// A plan over `view` that keeps edges inside clusters where it can.
    /// `cluster_of` tells where each member is; members without a cluster are
    /// grouped together as if they shared one.
    pub fn with_clusters(
        salt: &GroupSalt,
        view: &View,
        cluster_of: impl Fn(WorkerId) -> Option<String>,
    ) -> Self {
        let mut names: BTreeMap<Option<String>, u32> = BTreeMap::new();
        let clusters: Vec<Option<String>> = view.members().iter().map(|&w| cluster_of(w)).collect();
        for cluster in &clusters {
            names.entry(cluster.clone()).or_insert(0);
        }
        for (index, id) in names.values_mut().enumerate() {
            *id = index as u32;
        }
        let groups = clusters.iter().map(|s| names[s]).collect();
        let group_count = names.len().max(1) as u32;
        Self::build(salt, view, groups, group_count, true)
    }

    fn build(
        salt: &GroupSalt,
        view: &View,
        groups: Vec<u32>,
        group_count: u32,
        clustered: bool,
    ) -> Self {
        let mut scorer = Scorer::new(salt, MEMBER_DOMAIN, b"");
        let bases = view
            .members()
            .iter()
            .map(|&w| words(&scorer.score(w)))
            .collect();
        Self(Arc::new(PlanData {
            salt: salt.clone(),
            epoch: view.epoch(),
            members: view.members().to_vec(),
            bases,
            groups,
            group_count,
            clustered,
        }))
    }

    /// The epoch of the view this plan was made from.
    pub fn epoch(&self) -> u64 {
        self.0.epoch
    }

    /// The view's members, sorted.
    pub fn members(&self) -> &[WorkerId] {
        &self.0.members
    }

    /// Whether `worker` is a member of the plan's view.
    pub fn contains(&self, worker: WorkerId) -> bool {
        self.0.members.binary_search(&worker).is_ok()
    }

    /// The broadcast tree for the message `key` from `sender`. A `fanout`
    /// of 0 is treated as 1.
    pub fn tree(&self, sender: WorkerId, key: &[u8], fanout: usize) -> FanoutTree {
        let plan = &*self.0;
        let fanout = fanout.max(1);
        let seed = words(&plan.salt.score(MESSAGE_DOMAIN, key, sender));

        // Local node indices: the view's members, then the sender if it is
        // not one of them.
        let mut ids = plan.members.clone();
        let mut groups = plan.groups.clone();
        let mut group_count = plan.group_count;
        let root = match plan.members.binary_search(&sender) {
            Ok(i) => i,
            Err(_) => {
                ids.push(sender);
                // With clusters, a sender outside the view is a cluster of its own.
                groups.push(if plan.clustered { group_count } else { 0 });
                group_count += u32::from(plan.clustered);
                ids.len() - 1
            }
        };
        // A chain cannot both cross to another cluster and continue inside
        // its own, so a fan-out of 1 ignores clusters.
        if fanout == 1 || group_count == 1 {
            groups.iter_mut().for_each(|g| *g = 0);
            group_count = 1;
        }

        // Rank everyone but the sender by score, highest first.
        let mut ranked: Vec<(u64, WorkerId, u32)> = (0..plan.members.len())
            .filter(|&i| i != root)
            .map(|i| (member_score(plan.bases[i], seed), ids[i], i as u32))
            .collect();
        ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        // Split the ranking by cluster; each list starts with the cluster's head.
        let root_group = groups[root];
        let mut lists: Vec<Vec<u32>> = vec![Vec::new(); group_count as usize];
        lists[root_group as usize].push(root as u32);
        // Heads of the other clusters, in rank order, after the sender.
        let mut heads = vec![root as u32];
        for &(_, _, i) in &ranked {
            let list = &mut lists[groups[i as usize] as usize];
            if list.is_empty() {
                heads.push(i);
            }
            list.push(i);
        }

        let mut kids: Vec<Vec<u32>> = vec![Vec::new(); ids.len()];
        // The heads' own tree: the only edges that cross clusters.
        let cross = fanout.div_ceil(2);
        fill(&heads, cross, cross, &mut kids);
        // Each cluster's heap, under its head, with the head's remaining slots.
        for list in lists.iter().filter(|l| !l.is_empty()) {
            let head_slots = fanout - kids[list[0] as usize].len();
            fill(list, head_slots, fanout, &mut kids);
        }

        FanoutTree::from_children(plan.epoch, fanout, &ids, root, &kids, heads.len() - 1)
    }
}

/// Assigns parents breadth first: `list[0]` takes the next `root_slots`
/// members of `list` as children, then each following member takes the next
/// `slots`. Every member after the first gets exactly one parent, which
/// comes before it in `list`.
fn fill(list: &[u32], root_slots: usize, slots: usize, kids: &mut [Vec<u32>]) {
    debug_assert!(root_slots >= 1 || list.len() <= 1);
    let (mut parent, mut used, mut cap) = (0, 0, root_slots);
    for &child in &list[1..] {
        while used == cap {
            parent += 1;
            used = 0;
            cap = slots;
        }
        kids[list[parent] as usize].push(child);
        used += 1;
    }
}

/// The broadcast tree of one message: who forwards to whom.
///
/// Members are stored breadth first, so each member's children are one
/// contiguous slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FanoutTree {
    epoch: u64,
    fanout: usize,
    cross_cluster_edges: usize,
    /// Members, breadth first; the sender is first.
    order: Vec<WorkerId>,
    /// Per position in `order`: parent position (the root has itself).
    parent: Vec<u32>,
    /// Per position: depth, the root at 0.
    depth: Vec<u32>,
    /// Per position: where its children start in `order`, and how many.
    first_child: Vec<u32>,
    child_count: Vec<u32>,
    /// `(member, position)`, sorted by member, for lookups.
    index: Vec<(WorkerId, u32)>,
}

impl FanoutTree {
    fn from_children(
        epoch: u64,
        fanout: usize,
        ids: &[WorkerId],
        root: usize,
        kids: &[Vec<u32>],
        cross_cluster_edges: usize,
    ) -> Self {
        let n = ids.len();
        let mut tree = Self {
            epoch,
            fanout,
            cross_cluster_edges,
            order: Vec::with_capacity(n),
            parent: Vec::with_capacity(n),
            depth: Vec::with_capacity(n),
            first_child: Vec::with_capacity(n),
            child_count: Vec::with_capacity(n),
            index: Vec::with_capacity(n),
        };
        // Breadth-first walk; `local[k]` is the local index at position k.
        let mut local: Vec<u32> = Vec::with_capacity(n);
        local.push(root as u32);
        tree.parent.push(0);
        tree.depth.push(0);
        let mut k = 0;
        while k < local.len() {
            let node = local[k] as usize;
            tree.first_child.push(local.len() as u32);
            tree.child_count.push(kids[node].len() as u32);
            let d = tree.depth[k] + 1;
            for &c in &kids[node] {
                local.push(c);
                tree.parent.push(k as u32);
                tree.depth.push(d);
            }
            k += 1;
        }
        debug_assert_eq!(local.len(), n, "every member is placed exactly once");
        tree.order = local.iter().map(|&i| ids[i as usize]).collect();
        tree.index = tree
            .order
            .iter()
            .enumerate()
            .map(|(pos, &w)| (w, pos as u32))
            .collect();
        tree.index.sort_unstable();
        tree
    }

    fn position(&self, worker: WorkerId) -> Option<usize> {
        self.index
            .binary_search_by_key(&worker, |&(w, _)| w)
            .ok()
            .map(|i| self.index[i].1 as usize)
    }

    /// The epoch of the view the tree was computed from.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The sender, which is the root.
    pub fn sender(&self) -> WorkerId {
        self.order[0]
    }

    /// The fan-out the tree was built with.
    pub fn fanout(&self) -> usize {
        self.fanout
    }

    /// The number of members in the tree, the sender included.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Always false: a tree contains at least its sender.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Every member, breadth first; the sender is first.
    pub fn members(&self) -> &[WorkerId] {
        &self.order
    }

    /// Whether `worker` is in the tree.
    pub fn contains(&self, worker: WorkerId) -> bool {
        self.position(worker).is_some()
    }

    /// The members `worker` forwards the message to. Empty for leaves and
    /// for workers that are not in the tree.
    pub fn children(&self, worker: WorkerId) -> &[WorkerId] {
        match self.position(worker) {
            Some(p) => {
                let start = self.first_child[p] as usize;
                &self.order[start..start + self.child_count[p] as usize]
            }
            None => &[],
        }
    }

    /// The member `worker` receives the message from. `None` for the sender
    /// and for workers that are not in the tree.
    pub fn parent(&self, worker: WorkerId) -> Option<WorkerId> {
        match self.position(worker)? {
            0 => None,
            p => Some(self.order[self.parent[p] as usize]),
        }
    }

    /// The number of hops from the sender to `worker`.
    pub fn depth_of(&self, worker: WorkerId) -> Option<usize> {
        self.position(worker).map(|p| self.depth[p] as usize)
    }

    /// The number of hops from the sender to the farthest member.
    pub fn depth(&self) -> usize {
        self.depth.last().copied().unwrap_or(0) as usize
    }

    /// The number of edges between members of different clusters: one per
    /// cluster other than the sender's, or 0 for a plan without clusters.
    pub fn cross_cluster_edges(&self) -> usize {
        self.cross_cluster_edges
    }

    /// The depth of a heap of `n` members with fan-out `fanout`: the
    /// smallest `d` with `1 + f + ... + f^d >= n`. This is the depth of
    /// every tree without clusters.
    pub fn heap_depth(n: usize, fanout: usize) -> usize {
        let f = fanout.max(1);
        let (mut depth, mut level, mut covered) = (0, 1usize, 1usize);
        while covered < n {
            level = level.saturating_mul(f);
            covered = covered.saturating_add(level);
            depth += 1;
        }
        depth
    }

    /// An upper bound on the depth of a tree with clusters: the heads' tree,
    /// one hop into the cluster, then a full heap within the largest cluster.
    /// `clusters` counts the clusters with members, the sender's included.
    pub fn depth_bound(clusters: usize, largest_cluster: usize, fanout: usize) -> usize {
        if clusters <= 1 || fanout <= 1 {
            return Self::heap_depth(largest_cluster, fanout);
        }
        Self::heap_depth(clusters, fanout.div_ceil(2))
            + 1
            + Self::heap_depth(largest_cluster.saturating_sub(1), fanout)
    }
}

/// The members `me` forwards the message `key` from `sender` to, in the
/// broadcast tree over `view` without clusters.
///
/// This builds the whole tree; to compute many, make a [`FanoutPlan`] once
/// per view and cache the trees.
pub fn children(
    salt: &GroupSalt,
    view: &View,
    sender: WorkerId,
    key: &[u8],
    me: WorkerId,
    fanout: usize,
) -> Vec<WorkerId> {
    FanoutPlan::new(salt, view)
        .tree(sender, key, fanout)
        .children(me)
        .to_vec()
}

fn words(hash: &[u8; 32]) -> (u64, u64) {
    (
        u64::from_be_bytes(hash[..8].try_into().expect("8 bytes")),
        u64::from_be_bytes(hash[8..16].try_into().expect("8 bytes")),
    )
}

/// A member's score for one message: its per-view hash, folded with the
/// message's hash by a 128-bit multiply (as in wyhash), then finalized
/// (MurmurHash3's `fmix64`). Both inputs are keyed hashes, so the scores are
/// uniform and independent across messages.
fn member_score(base: (u64, u64), seed: (u64, u64)) -> u64 {
    let product = ((base.0 ^ seed.0) as u128) * ((base.1 ^ seed.1) as u128);
    let mut x = (product as u64) ^ ((product >> 64) as u64);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn salt() -> GroupSalt {
        GroupSalt::derive(b"fanout unit tests")
    }

    #[test]
    fn heap_layout_without_clusters() {
        let view = View::new(3, 1..=40);
        let tree = FanoutPlan::new(&salt(), &view).tree(7, b"m", 3);
        assert_eq!(tree.sender(), 7);
        assert_eq!(tree.len(), 40);
        assert_eq!(tree.depth(), FanoutTree::heap_depth(40, 3));
        // Position i has children 3i+1..=3i+3 in breadth-first order.
        let order = tree.members();
        for (i, &w) in order.iter().enumerate() {
            let expect: Vec<_> = (3 * i + 1..=3 * i + 3)
                .filter(|&c| c < order.len())
                .map(|c| order[c])
                .collect();
            assert_eq!(tree.children(w), &expect[..]);
        }
    }

    #[test]
    fn sender_outside_the_view_is_the_root() {
        let view = View::new(1, 1..=10);
        let tree = FanoutPlan::new(&salt(), &view).tree(99, b"k", 4);
        assert_eq!(tree.sender(), 99);
        assert_eq!(tree.len(), 11);
        assert_eq!(tree.parent(99), None);
        assert!(tree.children(12345).is_empty());
    }

    #[test]
    fn heap_depth_values() {
        assert_eq!(FanoutTree::heap_depth(1, 4), 0);
        assert_eq!(FanoutTree::heap_depth(5, 4), 1);
        assert_eq!(FanoutTree::heap_depth(6, 4), 2);
        assert_eq!(FanoutTree::heap_depth(1000, 8), 4);
        assert_eq!(FanoutTree::heap_depth(4, 1), 3);
    }

    #[test]
    fn convenience_function_matches_plan() {
        let view = View::new(1, 1..=50);
        let tree = FanoutPlan::new(&salt(), &view).tree(3, b"x", 5);
        for &w in view.members() {
            assert_eq!(children(&salt(), &view, 3, b"x", w, 5), tree.children(w));
        }
    }

    #[test]
    fn clusters_cross_once_per_cluster() {
        let view = View::new(1, 1..=60);
        let cluster = |w: WorkerId| Some(format!("s{}", w % 3));
        let plan = FanoutPlan::with_clusters(&salt(), &view, cluster);
        for k in 0..50u32 {
            let tree = plan.tree(1, &k.to_be_bytes(), 4);
            assert_eq!(tree.cross_cluster_edges(), 2);
            let crossing = tree
                .members()
                .iter()
                .filter(|&&w| tree.parent(w).is_some_and(|p| cluster(p) != cluster(w)))
                .count();
            assert_eq!(crossing, 2);
        }
    }
}
