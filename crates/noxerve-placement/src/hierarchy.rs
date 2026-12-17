//! The hierarchy: the subdominant ultrametric of a cost table, and its balls.
//!
//! The cost of communicating between two nodes is a symmetric dissimilarity
//! `d`: measured round trips, or a cost the operator declares with a
//! location path per node. It need not satisfy the triangle inequality. The
//! **hierarchy** is the subdominant ultrametric `u` of `d`:
//!
//! ```text
//! u(a, b) = min over paths a = x0, x1, ..., xk = b of max_i d(x_i, x_i+1)
//! ```
//!
//! the minimax path cost. It is the largest ultrametric below `d`, and it
//! satisfies the strong triangle inequality `u(a, c) <= max(u(a, b), u(b,
//! c))`. A **cluster** is a ball `B(p, r) = {q : u(p, q) <= r}`. Two balls
//! are nested or disjoint, every point of a ball is its centre, and the
//! balls of one radius partition the nodes, so the clusters form a rooted
//! tree: the dendrogram. A **node** is a cluster of height 0, and the
//! **root cluster** `B(p, ∞)` is everything.
//!
//! [`Hierarchy`] computes `u` by single linkage: Kruskal's algorithm over
//! the node pairs ordered by `(cost, smaller id, larger id)`, with integer
//! costs, so the result is the same on every platform and does not depend
//! on the order the table is given in. A pair the table does not state costs
//! `∞`, and a node the hierarchy does not list is alone at `∞` from every
//! other node.
//!
//! Whatever the costs say, every process that holds the same table at the
//! same hierarchy epoch computes the same hierarchy. So a cost a clock
//! measured may decide which processes are near, which is performance, but
//! never what is correct.
//!
//! The laws are the property tests in `tests/hierarchy_laws.rs`, specified
//! in `docs/protocol.md`, section 6.11.

use std::collections::BTreeMap;

/// Identifies a node: one machine, under one operating system.
pub type NodeId = u64;

/// A cost, a radius or a height: a value of `ℕ ∪ {∞}`.
///
/// Costs are integers (buckets, or the depth in a location path), so every
/// comparison is exact. `Finite(a) < Finite(b)` when `a < b`, and every
/// finite cost is below [`Cost::Infinite`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cost {
    /// A finite cost.
    Finite(u32),
    /// No route: farther than every finite cost.
    Infinite,
}

impl Cost {
    /// Cost 0: the radius of a node.
    pub const ZERO: Cost = Cost::Finite(0);
}

/// A child in the dendrogram while it is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Leaf(usize),
    Cluster(usize),
}

/// A cluster of the dendrogram while it is built.
#[derive(Clone, Debug)]
struct Built {
    height: Cost,
    /// The least node index below it: indices follow ids.
    least: usize,
    children: Vec<Part>,
}

fn least_of(part: Part, clusters: &[Built]) -> usize {
    match part {
        Part::Leaf(i) => i,
        Part::Cluster(c) => clusters[c].least,
    }
}

/// A cluster of the dendrogram: its height, the positions `lo..hi` of its
/// nodes in the leaf order, and the cluster just above it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    height: Cost,
    lo: usize,
    hi: usize,
    parent: Option<usize>,
}

/// An agreed hierarchy `(H_η, η)`: the subdominant ultrametric of a cost
/// table `D_η` over nodes, taken at the hierarchy epoch `η`.
///
/// Every process computes the same hierarchy from the same table. The epoch
/// names the table; it does not enter the computation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hierarchy {
    epoch: u64,
    /// The nodes, sorted by id.
    nodes: Vec<NodeId>,
    /// `position[i]` is the leaf position of `nodes[i]`.
    position: Vec<usize>,
    /// The nodes in leaf order: every cluster is a range of it, and the
    /// first node of a range is the cluster's least id.
    order: Vec<NodeId>,
    /// `leaf_parent[pos]` is the cluster just above the node at `pos`.
    leaf_parent: Vec<Option<usize>>,
    /// The clusters above the nodes, each with its height and range.
    spans: Vec<Span>,
}

impl Hierarchy {
    /// Computes the hierarchy of a cost table `D_η` over `nodes`, at the
    /// hierarchy epoch `epoch`.
    ///
    /// `costs` lists pairs `(a, b, d(a, b))`. The table is symmetric: a pair
    /// given more than once, in either order, costs the least of its
    /// entries. A pair the table does not list costs [`Cost::Infinite`], and
    /// so does a pair that names a node outside `nodes`, or a node with
    /// itself, which is ignored (`d(a, a) = 0` always).
    pub fn from_costs(
        epoch: u64,
        nodes: impl IntoIterator<Item = NodeId>,
        costs: impl IntoIterator<Item = (NodeId, NodeId, Cost)>,
    ) -> Self {
        let mut nodes: Vec<NodeId> = nodes.into_iter().collect();
        nodes.sort_unstable();
        nodes.dedup();
        let mut table: BTreeMap<(usize, usize), u32> = BTreeMap::new();
        for (a, b, cost) in costs {
            let Cost::Finite(cost) = cost else { continue };
            let (Ok(a), Ok(b)) = (nodes.binary_search(&a), nodes.binary_search(&b)) else {
                continue;
            };
            if a == b {
                continue;
            }
            let pair = (a.min(b), a.max(b));
            table
                .entry(pair)
                .and_modify(|c| *c = (*c).min(cost))
                .or_insert(cost);
        }
        Self::build(epoch, nodes, table)
    }

    /// Computes the hierarchy of declared location paths, at the hierarchy
    /// epoch `epoch`.
    ///
    /// Each node states a path of places, such as `["asia", "taipei",
    /// "rack-3"]`. With `K` the length of the longest path, two distinct
    /// nodes whose paths share a prefix of `c` places cost `K + 1 − c`: the
    /// node itself is the last step of its own path, so two nodes with the
    /// same path cost 1, and `d(a, b) = 0` only when `a = b`. This cost is
    /// already an ultrametric, so the hierarchy is the cost itself. A node
    /// given more than once keeps its least path, in lexicographic order.
    pub fn from_paths<P, S>(epoch: u64, paths: impl IntoIterator<Item = (NodeId, P)>) -> Self
    where
        P: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut declared: BTreeMap<NodeId, Vec<String>> = BTreeMap::new();
        for (node, path) in paths {
            let path: Vec<String> = path.into_iter().map(Into::into).collect();
            declared
                .entry(node)
                .and_modify(|p| {
                    if path < *p {
                        *p = path.clone();
                    }
                })
                .or_insert(path);
        }
        let nodes: Vec<NodeId> = declared.keys().copied().collect();
        let longest = declared.values().map(Vec::len).max().unwrap_or(0);
        // Sorted by path, two adjacent paths share the least common prefix
        // of any two paths between them, so the chain of adjacent pairs is a
        // minimum spanning tree of the declared cost.
        let mut sorted: Vec<(&Vec<String>, usize)> = declared.values().zip(0..).collect();
        sorted.sort();
        let mut table = BTreeMap::new();
        for w in sorted.windows(2) {
            let ((pa, a), (pb, b)) = (w[0], w[1]);
            let common = pa.iter().zip(pb).take_while(|(x, y)| x == y).count();
            let cost = u32::try_from(longest + 1 - common).unwrap_or(u32::MAX);
            table.insert((a.min(b), a.max(b)), cost);
        }
        Self::build(epoch, nodes, table)
    }

    /// Single linkage over the pairs of `table`, which are indices into
    /// `nodes`, ordered by `(cost, smaller id, larger id)`.
    fn build(epoch: u64, nodes: Vec<NodeId>, table: BTreeMap<(usize, usize), u32>) -> Self {
        let m = nodes.len();
        let mut edges: Vec<(u32, usize, usize)> =
            table.into_iter().map(|((a, b), c)| (c, a, b)).collect();
        // Indices follow the ids, so this is the order by (cost, ids).
        edges.sort_unstable();

        // Union-find over the nodes; each set's top part in the dendrogram.
        let mut set: Vec<usize> = (0..m).collect();
        fn find(set: &mut [usize], mut x: usize) -> usize {
            while set[x] != x {
                set[x] = set[set[x]];
                x = set[x];
            }
            x
        }
        let mut top: Vec<Part> = (0..m).map(Part::Leaf).collect();
        // Clusters under construction: height, least node index and
        // children; a cluster folded into another of the same height is
        // left empty.
        let mut clusters: Vec<Built> = Vec::new();
        for (cost, a, b) in edges {
            let (ra, rb) = (find(&mut set, a), find(&mut set, b));
            if ra == rb {
                continue;
            }
            let height = Cost::Finite(cost);
            let (ta, tb) = (top[ra], top[rb]);
            let least = least_of(ta, &clusters).min(least_of(tb, &clusters));
            // A cluster at the height of the merge absorbs the other side:
            // equal heights make one ball, never a chain of them.
            let at_height = |p: Part, clusters: &[Built]| match p {
                Part::Cluster(c) if clusters[c].height == height => Some(c),
                _ => None,
            };
            let merged = match (at_height(ta, &clusters), at_height(tb, &clusters)) {
                (Some(x), Some(y)) => {
                    let moved = std::mem::take(&mut clusters[y].children);
                    clusters[x].children.extend(moved);
                    clusters[x].least = least;
                    x
                }
                (Some(x), None) => {
                    clusters[x].children.push(tb);
                    clusters[x].least = least;
                    x
                }
                (None, Some(y)) => {
                    clusters[y].children.push(ta);
                    clusters[y].least = least;
                    y
                }
                (None, None) => {
                    clusters.push(Built {
                        height,
                        least,
                        children: vec![ta, tb],
                    });
                    clusters.len() - 1
                }
            };
            set[rb] = ra;
            top[ra] = Part::Cluster(merged);
        }
        // The components' tops; more than one meet at the root, at ∞.
        let mut roots: Vec<Part> = (0..m)
            .filter(|&i| find(&mut set, i) == i)
            .map(|i| top[i])
            .collect();
        let root = match roots.len() {
            0 => None,
            1 => roots.pop(),
            _ => {
                let least = roots.iter().map(|&p| least_of(p, &clusters)).min();
                clusters.push(Built {
                    height: Cost::Infinite,
                    least: least.unwrap_or(0),
                    children: roots,
                });
                Some(Part::Cluster(clusters.len() - 1))
            }
        };

        // Lay the leaves out depth first, children by their least id, so
        // that every cluster is a range that starts with its least id.
        let mut hierarchy = Hierarchy {
            epoch,
            position: vec![0; m],
            order: Vec::with_capacity(m),
            leaf_parent: vec![None; m],
            spans: Vec::new(),
            nodes,
        };
        let Some(root) = root else {
            return hierarchy;
        };
        // An explicit stack: a chain of clusters may be as deep as the
        // number of nodes.
        enum Step {
            Enter(Part, Option<usize>),
            Leave(usize),
        }
        let mut stack = vec![Step::Enter(root, None)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(Part::Leaf(i), parent) => {
                    let pos = hierarchy.order.len();
                    hierarchy.order.push(hierarchy.nodes[i]);
                    hierarchy.position[i] = pos;
                    hierarchy.leaf_parent[pos] = parent;
                }
                Step::Enter(Part::Cluster(c), parent) => {
                    let span = hierarchy.spans.len();
                    hierarchy.spans.push(Span {
                        height: clusters[c].height,
                        lo: hierarchy.order.len(),
                        hi: 0,
                        parent,
                    });
                    stack.push(Step::Leave(span));
                    let mut children = clusters[c].children.clone();
                    children.sort_by_key(|&p| least_of(p, &clusters));
                    for child in children.into_iter().rev() {
                        stack.push(Step::Enter(child, Some(span)));
                    }
                }
                Step::Leave(span) => hierarchy.spans[span].hi = hierarchy.order.len(),
            }
        }
        hierarchy
    }

    /// The hierarchy epoch `η` of the cost table this was computed from.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The nodes the cost table lists, sorted by id.
    pub fn nodes(&self) -> &[NodeId] {
        &self.nodes
    }

    /// Whether the cost table lists `node`.
    pub fn contains(&self, node: NodeId) -> bool {
        self.nodes.binary_search(&node).is_ok()
    }

    fn position_of(&self, node: NodeId) -> Option<usize> {
        self.nodes
            .binary_search(&node)
            .ok()
            .map(|i| self.position[i])
    }

    /// `u(a, b)`: the least, over paths from `a` to `b`, of the largest cost
    /// along the path. `u(a, a) = 0`, and a node the table does not list is
    /// at `∞` from every other node.
    pub fn distance(&self, a: NodeId, b: NodeId) -> Cost {
        self.around(a).distance(b)
    }

    /// The hierarchy as seen from `node`: distances from it, and the balls
    /// around it.
    pub fn around(&self, node: NodeId) -> Around<'_> {
        let mut chain = Vec::new();
        if let Some(pos) = self.position_of(node) {
            chain.push((Cost::ZERO, pos, pos + 1));
            let mut up = self.leaf_parent[pos];
            while let Some(s) = up {
                let span = &self.spans[s];
                chain.push((span.height, span.lo, span.hi));
                up = span.parent;
            }
        }
        Around {
            hierarchy: self,
            node,
            chain,
        }
    }

    /// The ball `B(node, radius)`: the cluster around `node` of radius
    /// `radius`.
    pub fn ball(&self, node: NodeId, radius: Cost) -> Ball<'_> {
        self.around(node).ball(radius)
    }

    /// `cover(k)` around `node`: the least radius `r` for which `B(node, r)`
    /// holds at least `k` of `nodes`, counted with repetition (one entry per
    /// candidate, so two workers on one node count twice); [`Cost::Infinite`]
    /// when fewer than `k` are given. `cover(0) = 0`.
    pub fn cover(&self, node: NodeId, k: usize, nodes: impl IntoIterator<Item = NodeId>) -> Cost {
        if k == 0 {
            return Cost::ZERO;
        }
        let around = self.around(node);
        let mut distances: Vec<Cost> = nodes.into_iter().map(|n| around.distance(n)).collect();
        if distances.len() < k {
            return Cost::Infinite;
        }
        let (_, kth, _) = distances.select_nth_unstable(k - 1);
        *kth
    }
}

/// The hierarchy as seen from one node: the chain of clusters that contain
/// it, from the node up to the root.
#[derive(Clone, Debug)]
pub struct Around<'h> {
    hierarchy: &'h Hierarchy,
    node: NodeId,
    /// `(height, lo, hi)` of each cluster containing the node, the node
    /// itself first; heights grow and ranges nest along it.
    chain: Vec<(Cost, usize, usize)>,
}

impl<'h> Around<'h> {
    /// The node this is seen from.
    pub fn node(&self) -> NodeId {
        self.node
    }

    /// `u(self.node(), other)`.
    pub fn distance(&self, other: NodeId) -> Cost {
        if other == self.node {
            return Cost::ZERO;
        }
        let Some(pos) = self.hierarchy.position_of(other) else {
            return Cost::Infinite;
        };
        // The clusters nest along the chain, so the first that holds `other`
        // is found by bisection; its height is the distance.
        let i = self
            .chain
            .partition_point(|&(_, lo, hi)| !(lo <= pos && pos < hi));
        self.chain.get(i).map_or(Cost::Infinite, |c| c.0)
    }

    /// The ball `B(self.node(), radius)`.
    pub fn ball(&self, radius: Cost) -> Ball<'h> {
        if radius == Cost::Infinite {
            return Ball {
                hierarchy: self.hierarchy,
                extent: Extent::Root,
            };
        }
        let i = self.chain.partition_point(|&(h, _, _)| h <= radius);
        let extent = match i.checked_sub(1).map(|i| self.chain[i]) {
            Some((height, lo, hi)) => Extent::Range { height, lo, hi },
            None => Extent::Lone(self.node),
        };
        Ball {
            hierarchy: self.hierarchy,
            extent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extent {
    /// The root cluster: every node, listed or not.
    Root,
    /// Positions `lo..hi` of the leaf order.
    Range { height: Cost, lo: usize, hi: usize },
    /// A node the table does not list, at a finite radius: itself alone.
    Lone(NodeId),
}

/// A cluster `B(p, r)` of a hierarchy.
#[derive(Clone, Copy, Debug)]
pub struct Ball<'h> {
    hierarchy: &'h Hierarchy,
    extent: Extent,
}

impl PartialEq for Ball<'_> {
    /// Two balls of one hierarchy are equal when they hold the same nodes.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.hierarchy, other.hierarchy) && self.extent == other.extent
    }
}

impl Eq for Ball<'_> {}

impl Ball<'_> {
    /// Whether `node` lies in the ball.
    pub fn contains(&self, node: NodeId) -> bool {
        match self.extent {
            Extent::Root => true,
            Extent::Range { lo, hi, .. } => self
                .hierarchy
                .position_of(node)
                .is_some_and(|p| lo <= p && p < hi),
            Extent::Lone(n) => n == node,
        }
    }

    /// Whether this is the root cluster, which holds every node.
    pub fn is_root(&self) -> bool {
        self.extent == Extent::Root
    }

    /// The height `h(C)`: the largest distance between two nodes of the
    /// ball, and the least radius for which it is a ball around each of
    /// them. The root cluster's height is `∞`.
    pub fn height(&self) -> Cost {
        match self.extent {
            Extent::Root => Cost::Infinite,
            Extent::Range { height, .. } => height,
            Extent::Lone(_) => Cost::ZERO,
        }
    }

    /// The ball's least node id: the same whichever of its nodes it was
    /// computed around. `None` for the root cluster, which also holds nodes
    /// the table does not list.
    pub fn least(&self) -> Option<NodeId> {
        match self.extent {
            Extent::Root => None,
            Extent::Range { lo, .. } => Some(self.hierarchy.order[lo]),
            Extent::Lone(n) => Some(n),
        }
    }

    /// The nodes of the table that lie in the ball, sorted by id. The root
    /// cluster also holds every node the table does not list.
    pub fn nodes(&self) -> Vec<NodeId> {
        let mut nodes = match self.extent {
            Extent::Root => self.hierarchy.order.clone(),
            Extent::Range { lo, hi, .. } => self.hierarchy.order[lo..hi].to_vec(),
            Extent::Lone(n) => vec![n],
        };
        nodes.sort_unstable();
        nodes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(c: u32) -> Cost {
        Cost::Finite(c)
    }

    /// The example of `docs/foundations.md`: nodes 1 and 2 at height 2,
    /// node 3 joins at 4, nodes 4 and 5 at 5, and everything at 7.
    fn example() -> Hierarchy {
        Hierarchy::from_costs(
            3,
            1..=5,
            [
                (1, 2, f(2)),
                (2, 3, f(4)),
                (1, 3, f(6)),
                (4, 5, f(5)),
                (3, 4, f(7)),
                (1, 5, f(9)),
            ],
        )
    }

    #[test]
    fn distances_are_minimax_path_costs() {
        let h = example();
        assert_eq!(h.distance(1, 1), Cost::ZERO);
        assert_eq!(h.distance(1, 2), f(2));
        assert_eq!(h.distance(1, 3), f(4));
        assert_eq!(h.distance(4, 5), f(5));
        assert_eq!(h.distance(2, 5), f(7));
        assert_eq!(h.distance(1, 99), Cost::Infinite);
        assert_eq!(h.epoch(), 3);
    }

    #[test]
    fn balls_follow_the_example() {
        let h = example();
        assert_eq!(h.ball(1, f(0)).nodes(), vec![1]);
        assert_eq!(h.ball(1, f(3)).nodes(), vec![1, 2]);
        assert_eq!(h.ball(2, f(4)).nodes(), vec![1, 2, 3]);
        assert_eq!(h.ball(1, f(6)).nodes(), vec![1, 2, 3]);
        assert_eq!(h.ball(5, f(6)).nodes(), vec![4, 5]);
        assert_eq!(h.ball(1, f(7)).nodes(), vec![1, 2, 3, 4, 5]);
        assert!(!h.ball(1, f(7)).contains(99));
        assert!(h.ball(1, Cost::Infinite).contains(99));
        assert_eq!(h.ball(1, f(3)).height(), f(2));
        assert_eq!(h.ball(5, f(6)).least(), Some(4));
    }

    #[test]
    fn missing_pairs_are_infinitely_far() {
        let h = Hierarchy::from_costs(0, [1, 2, 3], [(1, 2, f(1))]);
        assert_eq!(h.distance(1, 3), Cost::Infinite);
        assert_eq!(h.ball(1, f(1_000)).nodes(), vec![1, 2]);
        assert!(h.ball(3, Cost::Infinite).is_root());
    }

    #[test]
    fn paths_give_their_declared_cost() {
        let h = Hierarchy::from_paths(
            0,
            [
                (1, vec!["asia", "taipei", "rack-3"]),
                (2, vec!["asia", "taipei", "rack-3"]),
                (3, vec!["asia", "taipei", "rack-4"]),
                (4, vec!["asia", "tokyo", "rack-1"]),
                (5, vec!["europe", "paris", "rack-1"]),
            ],
        );
        assert_eq!(h.distance(1, 2), f(1));
        assert_eq!(h.distance(1, 3), f(2));
        assert_eq!(h.distance(1, 4), f(3));
        assert_eq!(h.distance(1, 5), f(4));
    }

    #[test]
    fn cover_counts_candidates() {
        let h = example();
        assert_eq!(h.cover(1, 0, []), Cost::ZERO);
        assert_eq!(h.cover(1, 1, [1, 4]), Cost::ZERO);
        assert_eq!(h.cover(1, 2, [1, 4]), f(7));
        assert_eq!(h.cover(1, 2, [3, 3]), f(4));
        assert_eq!(h.cover(1, 3, [3, 3]), Cost::Infinite);
    }
}
